//! Per-session desktop duplication. The capture thread owns all COM and GDI resources.
use crate::{
    CapturedFrame, PlatformBundle, PlatformError, ScreenCapturer, diagnostics::ScrollFallback,
};
use bs_core::IntRect;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_ABORT, E_NOINTERFACE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
    },
    core::{HRESULT, Interface, Result as WinResult},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

impl ScrollFallback {
    fn reason(stage: &'static str) -> Self {
        Self {
            stage,
            code: None,
            trigger: None,
        }
    }

    fn error(stage: &'static str, code: HRESULT) -> Self {
        Self {
            code: Some(code.0),
            ..Self::reason(stage)
        }
    }
}

fn failed(stage: &'static str) -> impl Fn(windows::core::Error) -> ScrollFallback {
    move |error| ScrollFallback::error(stage, error.code())
}

#[derive(Debug, PartialEq, Eq)]
pub enum StreamCaptureFrame {
    Changed(Arc<CapturedFrame>),
    Unchanged,
}

struct GdiRegionCapturer {
    capture: Box<dyn FnMut() -> Result<CapturedFrame, PlatformError>>,
    last_start: Option<Instant>,
}

impl GdiRegionCapturer {
    fn new(region: IntRect) -> Result<Self, PlatformError> {
        Ok(Self {
            capture: Box::new(PlatformBundle.region_capturer(region)?),
            last_start: None,
        })
    }

    fn read(
        &mut self,
        timeout_ms: u32,
        present_at: &mut Instant,
    ) -> Result<CapturedFrame, PlatformError> {
        // Pace start-to-start, including the time BitBlt itself took. A final
        // zero-timeout read and the first read after a downgrade never wait.
        if let Some(start) = self.last_start {
            let interval = Duration::from_millis(timeout_ms.into());
            if let Some(wait) = interval.checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
        }
        *present_at = Instant::now();
        self.last_start = Some(*present_at);
        (self.capture)()
    }
}

/// A fixed screen region, sampled on the thread which opened the stream.
pub struct StreamRegionCapturer {
    region: IntRect,
    dxgi: Option<DxgiRegionCapturer>,
    gdi: Option<GdiRegionCapturer>,
    fallback: Option<ScrollFallback>,
    busy_reads: u8,
    retried: bool,
    present_at: Instant,
    previous: Option<Arc<CapturedFrame>>,
    has_baseline: bool,
}

impl PlatformBundle {
    pub fn stream_region_capturer(
        &self,
        region: IntRect,
    ) -> Result<StreamRegionCapturer, PlatformError> {
        StreamRegionCapturer::open(region, DxgiRegionCapturer::try_new(region))
    }
}

impl StreamRegionCapturer {
    fn open(
        region: IntRect,
        result: Result<DxgiRegionCapturer, ScrollFallback>,
    ) -> Result<Self, PlatformError> {
        let (dxgi, gdi, fallback) = match result {
            Ok(dxgi) => (Some(dxgi), None, None),
            Err(reason) => (None, Some(GdiRegionCapturer::new(region)?), Some(reason)),
        };
        Ok(Self {
            region,
            dxgi,
            gdi,
            fallback,
            busy_reads: 0,
            retried: false,
            present_at: Instant::now(),
            previous: None,
            has_baseline: false,
        })
    }

    pub fn backend_name(&self) -> &'static str {
        if self.dxgi.is_some() { "dxgi" } else { "gdi" }
    }

    pub fn fallback_reason(&self) -> Option<ScrollFallback> {
        self.fallback
    }

    /// DXGI compositor time, GDI read start, or observation time for an idle tick.
    pub fn present_at(&self) -> Instant {
        self.present_at
    }

    pub fn next_frame(&mut self, timeout_ms: u32) -> Result<StreamCaptureFrame, PlatformError> {
        self.read(timeout_ms, false, &|| false)
    }

    /// The caller paces GDI with its interruptible wait. Only DXGI waits for a frame.
    pub fn next_frame_cancellable(
        &mut self,
        timeout_ms: u32,
        cancelled: impl Fn() -> bool,
    ) -> Result<StreamCaptureFrame, PlatformError> {
        self.read(
            if self.dxgi.is_some() { timeout_ms } else { 0 },
            false,
            &cancelled,
        )
    }

    pub fn capture_final_frame(
        &mut self,
        cancelled: impl Fn() -> bool,
    ) -> Result<StreamCaptureFrame, PlatformError> {
        self.read(0, true, &cancelled)
    }

    fn read(
        &mut self,
        timeout_ms: u32,
        final_frame: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<StreamCaptureFrame, PlatformError> {
        while let Some(dxgi) = &self.dxgi {
            let result = dxgi.read(timeout_ms, cancelled);
            if cancelled() {
                return Err(PlatformError::Unavailable("长截图采集已取消"));
            }
            let sample = match result {
                Ok(sample) => sample,
                Err(error) if self.transient_busy(error) => DxgiSample::Busy,
                Err(error) => {
                    self.recover(error);
                    continue;
                }
            };
            let region = self.region;
            return self.resolve(sample, final_frame, || {
                PlatformBundle.capture_region_rgba(region)
            });
        }
        if cancelled() {
            return Err(PlatformError::Unavailable("长截图采集已取消"));
        }
        if self.gdi.is_none() {
            self.gdi = Some(GdiRegionCapturer::new(self.region)?);
        }
        let frame = self
            .gdi
            .as_mut()
            .expect("GDI initialized")
            .read(timeout_ms, &mut self.present_at)?;
        Ok(self.classify(frame))
    }

    fn resolve(
        &mut self,
        sample: DxgiSample,
        final_frame: bool,
        snapshot: impl FnOnce() -> Result<CapturedFrame, PlatformError>,
    ) -> Result<StreamCaptureFrame, PlatformError> {
        let frame = match sample {
            DxgiSample::Pixels(frame, present_at) => {
                self.busy_reads = 0;
                self.present_at = present_at;
                frame
            }
            DxgiSample::Busy => {
                // The acquired frame has been released. Don't lose a wheel
                // step or the final frame while keeping duplication alive.
                self.present_at = Instant::now();
                snapshot()?
            }
            DxgiSample::Timeout | DxgiSample::PointerOnly => {
                self.present_at = Instant::now();
                // An idle notification supplies no pixels. The first surface can
                // even be uninitialized. Verify both baseline and cutoff once.
                if self.has_baseline && !final_frame {
                    return Ok(StreamCaptureFrame::Unchanged);
                }
                snapshot()?
            }
        };
        self.has_baseline = true;
        Ok(self.classify(frame))
    }

    fn transient_busy(&mut self, error: ScrollFallback) -> bool {
        if error.code != Some(DXGI_ERROR_WAS_STILL_DRAWING.0) {
            return false;
        }
        self.busy_reads += 1;
        self.busy_reads < 3
    }

    fn recover(&mut self, error: ScrollFallback) {
        // A process can have only one duplication per output. Drop the
        // old device before enumerating the new desktop layout.
        self.dxgi = None;
        self.has_baseline = false;
        self.busy_reads = 0;
        self.fallback = Some(error);
        if !self.retried
            && matches!(
                error.code.map(HRESULT),
                Some(DXGI_ERROR_ACCESS_LOST | DXGI_ERROR_INVALID_CALL)
            )
        {
            self.retried = true;
            match DxgiRegionCapturer::try_new(self.region) {
                Ok(dxgi) => {
                    self.dxgi = Some(dxgi);
                    self.fallback = None;
                }
                Err(reason) => {
                    self.fallback = Some(ScrollFallback {
                        trigger: error.code,
                        ..reason
                    })
                }
            }
        }
    }

    fn classify(&mut self, frame: CapturedFrame) -> StreamCaptureFrame {
        if self.previous.as_deref() == Some(&frame) {
            return StreamCaptureFrame::Unchanged;
        }
        let frame = Arc::new(frame);
        self.previous = Some(Arc::clone(&frame));
        StreamCaptureFrame::Changed(frame)
    }
}

fn source_box(region: IntRect, output: &DXGI_OUTPUT_DESC) -> Result<D3D11_BOX, ScrollFallback> {
    let screen = output.DesktopCoordinates;
    if region.is_empty()
        || region.x < screen.left
        || region.y < screen.top
        || region
            .x
            .checked_add(region.width)
            .is_none_or(|x| x > screen.right)
        || region
            .y
            .checked_add(region.height)
            .is_none_or(|y| y > screen.bottom)
    {
        return Err(ScrollFallback::reason("region_outside_output"));
    }
    if !output.AttachedToDesktop.as_bool() {
        return Err(ScrollFallback::reason("detached_output"));
    }
    if output.Rotation != DXGI_MODE_ROTATION_IDENTITY {
        return Err(ScrollFallback::reason("rotated_output"));
    }
    let left = region.x.abs_diff(screen.left);
    let top = region.y.abs_diff(screen.top);
    Ok(D3D11_BOX {
        left,
        top,
        front: 0,
        right: left + region.width as u32,
        bottom: top + region.height as u32,
        back: 1,
    })
}

enum DxgiSample {
    Pixels(CapturedFrame, Instant),
    Timeout,
    PointerOnly,
    Busy,
}

struct DxgiRegionCapturer {
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    context: ID3D11DeviceContext,
    source: D3D11_BOX,
}

struct FrameGuard<'a>(Option<&'a IDXGIOutputDuplication>);
impl FrameGuard<'_> {
    fn release(mut self) -> Result<(), HRESULT> {
        let duplication = self.0.take().expect("acquired frame");
        unsafe { duplication.ReleaseFrame() }.map_err(|e| e.code())
    }
}
impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        if let Some(duplication) = self.0.take() {
            // Backup only for unwinding. Normal exits report release failures.
            let _ = unsafe { duplication.ReleaseFrame() };
        }
    }
}

struct MapGuard<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);
impl Drop for MapGuard<'_> {
    fn drop(&mut self) {
        unsafe { self.0.Unmap(self.1, 0) }
    }
}

impl DxgiRegionCapturer {
    fn try_new(region: IntRect) -> Result<Self, ScrollFallback> {
        if region.is_empty() {
            return Err(ScrollFallback::reason("empty_region"));
        }
        if unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0 {
            return Err(ScrollFallback::reason("remote_session"));
        }
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(failed("factory"))?;
        let mut reason = ScrollFallback::reason("no_output");
        let mut owner_failure = None;
        for i in 0.. {
            let adapter = match unsafe { factory.EnumAdapters1(i) } {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(owner_failure.unwrap_or_else(|| failed("enum_adapters")(e))),
            };
            for j in 0.. {
                let output = match unsafe { adapter.EnumOutputs(j) } {
                    Ok(output) => output,
                    Err(e) => {
                        if e.code() != DXGI_ERROR_NOT_FOUND {
                            reason = failed("enum_outputs")(e);
                        }
                        break;
                    }
                };
                let source = unsafe { output.GetDesc() }
                    .map_err(failed("output_desc"))
                    .and_then(|desc| source_box(region, &desc));
                match source {
                    Ok(source) => match Self::duplicate(&adapter, &output, source) {
                        Ok(capture) => return Ok(capture),
                        Err(e) => owner_failure = Some(e),
                    },
                    Err(e) if reason.stage == "no_output" || e.stage != "region_outside_output" => {
                        reason = e
                    }
                    Err(_) => {}
                }
            }
        }
        Err(owner_failure.unwrap_or(reason))
    }

    fn duplicate(
        adapter: &IDXGIAdapter1,
        output: &IDXGIOutput,
        source: D3D11_BOX,
    ) -> Result<Self, ScrollFallback> {
        // DuplicateOutput converts to BGRA8 even on HDR displays. Check the
        // actual output first, tolerating older systems without IDXGIOutput6.
        match output.cast::<IDXGIOutput6>() {
            Ok(output) => {
                let desc = unsafe { output.GetDesc1() }.map_err(failed("output_desc1"))?;
                if desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 {
                    return Err(ScrollFallback::reason("unsupported_color_space"));
                }
            }
            Err(e) if e.code() == E_NOINTERFACE => {}
            Err(e) => return Err(failed("output6")(e)),
        }
        let output: IDXGIOutput1 = output.cast().map_err(failed("output1"))?;
        let (mut device, mut context, mut staging) = (None, None, None);
        // An explicit adapter requires UNKNOWN, including on hybrid GPU systems.
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(failed("create_device"))?;
            let device = device.ok_or(ScrollFallback::reason("missing_device"))?;
            let duplication = output
                .DuplicateOutput(&device)
                .map_err(failed("duplicate_output"))?;
            // The display mode can change between enumeration and duplication.
            // Never submit an out-of-bounds GPU copy on that transition.
            let current = duplication.GetDesc();
            if current.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                return Err(ScrollFallback::reason("duplication_rotation"));
            }
            if current.ModeDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(ScrollFallback::reason("duplication_format"));
            }
            if source.right > current.ModeDesc.Width || source.bottom > current.ModeDesc.Height {
                return Err(ScrollFallback::reason("output_resized"));
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: source.right - source.left,
                Height: source.bottom - source.top,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(failed("create_staging"))?;
            Ok(Self {
                duplication,
                staging: staging.ok_or(ScrollFallback::reason("missing_staging"))?,
                context: context.ok_or(ScrollFallback::reason("missing_context"))?,
                source,
            })
        }
    }

    fn read(
        &self,
        timeout_ms: u32,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DxgiSample, ScrollFallback> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let started = Instant::now();
        if let Err(error) = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            if error.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(DxgiSample::Timeout);
            }
            return Err(failed("acquire_frame")(error));
        }
        let frame = FrameGuard(Some(&self.duplication));
        let sample = if pointer_only(&info) {
            Ok(DxgiSample::PointerOnly)
        } else {
            let present_at = present_time(started, info.LastPresentTime);
            self.read_pixels(resource, cancelled)
                .map(|pixels| DxgiSample::Pixels(pixels, present_at))
        };
        // read_pixels has already unmapped the staging texture, even on error.
        frame
            .release()
            .map_err(|code| ScrollFallback::error("release_frame", code))?;
        sample
    }

    fn read_pixels(
        &self,
        resource: Option<IDXGIResource>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<CapturedFrame, ScrollFallback> {
        let desktop: ID3D11Texture2D = resource
            .ok_or(ScrollFallback::reason("missing_resource"))?
            .cast()
            .map_err(failed("desktop_texture"))?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.CopySubresourceRegion(
                &self.staging,
                0,
                0,
                0,
                0,
                &desktop,
                0,
                Some(&self.source),
            );
            // Submit the copy before polling Map(DO_NOT_WAIT).
            self.context.Flush();
        }
        map_with_retry(cancelled, || unsafe {
            self.context.Map(
                &self.staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
        })
        .map_err(failed("map_staging"))?;
        let _map = MapGuard(&self.context, &self.staging);
        let width = self.source.right - self.source.left;
        let height = self.source.bottom - self.source.top;
        // SAFETY: this successful Map remains live for the entire conversion
        // and the staging texture was allocated with exactly these dimensions.
        let rgba = unsafe { mapped_rgba(&mapped, width, height) }
            .ok_or(ScrollFallback::reason("invalid_mapped_rows"))?;
        Ok(CapturedFrame {
            width,
            height,
            rgba,
        })
    }
}

fn pointer_only(info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
    info.LastPresentTime == 0 && info.TotalMetadataBufferSize == 0
}

fn map_with_retry(
    cancelled: &dyn Fn() -> bool,
    mut map: impl FnMut() -> WinResult<()>,
) -> WinResult<()> {
    let start = Instant::now();
    loop {
        if cancelled() {
            return Err(E_ABORT.into());
        }
        match map() {
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                if start.elapsed() >= Duration::from_millis(12) {
                    return Err(e);
                }
                // Keep short GPU copies fast, then yield the core during a stall.
                if start.elapsed() < Duration::from_micros(250) {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_micros(250));
                }
            }
            result => return result,
        }
    }
}

// A pending frame may have been presented before both AcquireNextFrame
// and the last wheel dispatch. Preserve that ordering across readback.
fn present_time(started: Instant, present: i64) -> Instant {
    let received = Instant::now();
    let (mut counter, mut frequency) = (0, 0);
    if present <= 0
        || unsafe { QueryPerformanceCounter(&mut counter) }.is_err()
        || unsafe { QueryPerformanceFrequency(&mut frequency) }.is_err()
        || frequency <= 0
        || present > counter
    {
        return started;
    }
    let age = Duration::from_secs_f64((counter - present) as f64 / frequency as f64);
    sample_time(started, received, age)
}

fn sample_time(started: Instant, received: Instant, age: Duration) -> Instant {
    received.checked_sub(age).unwrap_or(started)
}

/// Safety: each of the height mapped rows must contain width initialized BGRA pixels.
unsafe fn mapped_rgba(
    mapped: &D3D11_MAPPED_SUBRESOURCE,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let stride = mapped.RowPitch as usize;
    let (width, height) = (width as usize, height as usize);
    if mapped.pData.is_null()
        || stride < width.checked_mul(4)?
        || stride.checked_mul(height)? > isize::MAX as usize
    {
        return None;
    }
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        // Do not form a slice over potentially uninitialized row padding.
        let row = unsafe {
            std::slice::from_raw_parts(mapped.pData.byte_add(y * stride).cast::<[u8; 4]>(), width)
        };
        pixels.extend(row.iter().map(|&[b, g, r, _]| [r, g, b, 255]));
    }
    Some(pixels.into_flattened())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::RECT;
    use windows_sys::Win32::{
        Foundation::HWND,
        Graphics::{Dwm::DwmFlush, Gdi::*},
        System::Threading::*,
        UI::WindowsAndMessaging::*,
    };

    #[test]
    fn only_a_single_attached_unrotated_output_can_supply_the_whole_region() {
        let mut output = DXGI_OUTPUT_DESC {
            DesktopCoordinates: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            AttachedToDesktop: true.into(),
            Rotation: DXGI_MODE_ROTATION_IDENTITY,
            ..Default::default()
        };
        let region = IntRect::new(1280, 280, 640, 800);
        let b = source_box(region, &output).unwrap();
        assert_eq!((b.left, b.top, b.right, b.bottom), (1280, 280, 1920, 1080));
        for r in [
            IntRect::new(-1, 0, 2, 1),
            IntRect::new(1500, 0, 640, 800),
            IntRect::new(0, 800, 640, 800),
            IntRect::new(0, 0, 0, 800),
            IntRect::new(1, 1, i32::MAX, 800),
        ] {
            assert_eq!(
                source_box(r, &output).unwrap_err().stage,
                "region_outside_output"
            );
        }
        output.Rotation = DXGI_MODE_ROTATION_ROTATE90;
        assert_eq!(
            source_box(region, &output).unwrap_err().stage,
            "rotated_output"
        );
        output.Rotation = DXGI_MODE_ROTATION_IDENTITY;
        output.AttachedToDesktop = false.into();
        assert_eq!(
            source_box(region, &output).unwrap_err().stage,
            "detached_output"
        );
    }

    #[test]
    fn negative_monitor_coordinates_are_relative_to_the_owning_output() {
        let output = DXGI_OUTPUT_DESC {
            DesktopCoordinates: RECT {
                left: -1920,
                top: -200,
                right: 0,
                bottom: 880,
            },
            AttachedToDesktop: true.into(),
            Rotation: DXGI_MODE_ROTATION_IDENTITY,
            ..Default::default()
        };
        let b = source_box(IntRect::new(-1720, -120, 640, 800), &output).unwrap();
        assert_eq!((b.left, b.top, b.right, b.bottom), (200, 80, 840, 880));
        assert!(source_box(IntRect::new(-1, 0, 2, 1), &output).is_err());
    }

    #[test]
    fn timestamp_distinguishes_motion_during_the_wait_from_a_pending_frame() {
        let started = Instant::now();
        let wheel = started + Duration::from_millis(1);
        let received = started + Duration::from_millis(10);
        let present = sample_time(started, received, Duration::from_millis(2));
        assert_eq!(present, started + Duration::from_millis(8));
        assert!(present > wheel);
        assert!(sample_time(started, received, Duration::from_secs(2)) < wheel);
        let at = |ms| started + Duration::from_millis(ms);
        assert_eq!(
            sample_time(at(110), at(112), Duration::from_millis(22)),
            at(90)
        );
    }

    #[test]
    fn pointer_only_events_skip_readback_only_after_the_baseline() {
        let mut info = DXGI_OUTDUPL_FRAME_INFO {
            LastMouseUpdateTime: 1,
            ..Default::default()
        };
        assert!(pointer_only(&info));
        info.TotalMetadataBufferSize = 16;
        assert!(!pointer_only(&info));
        info.TotalMetadataBufferSize = 0;
        info.LastPresentTime = 2;
        assert!(!pointer_only(&info));
    }

    fn pixel(level: u8) -> CapturedFrame {
        CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![level, 0, 0, 255],
        }
    }

    fn test_stream() -> StreamRegionCapturer {
        StreamRegionCapturer {
            region: IntRect::default(),
            dxgi: None,
            gdi: None,
            fallback: None,
            busy_reads: 0,
            retried: false,
            previous: None,
            has_baseline: false,
            present_at: Instant::now(),
        }
    }

    #[test]
    fn first_timeout_reads_a_baseline_and_shares_it_with_the_queue() {
        let mut stream = test_stream();
        let StreamCaptureFrame::Changed(frame) = stream
            .resolve(DxgiSample::Timeout, false, || Ok(pixel(1)))
            .unwrap()
        else {
            panic!("missing baseline");
        };
        assert!(Arc::ptr_eq(&frame, stream.previous.as_ref().unwrap()));
        assert_eq!(
            stream
                .resolve(DxgiSample::Timeout, false, || panic!("redundant read"))
                .unwrap(),
            StreamCaptureFrame::Unchanged
        );
        assert_eq!(
            stream
                .resolve(DxgiSample::Timeout, true, || Ok(pixel(2)))
                .unwrap(),
            StreamCaptureFrame::Changed(Arc::new(pixel(2)))
        );
    }

    #[test]
    fn timeout_after_access_loss_verifies_pixels_against_the_old_baseline() {
        let mut stream = test_stream();
        stream
            .resolve(
                DxgiSample::Pixels(pixel(1), Instant::now()),
                false,
                || panic!(),
            )
            .unwrap();
        // Empty synthetic region avoids opening a real duplication in unit tests.
        stream.recover(ScrollFallback::error(
            "acquire_frame",
            DXGI_ERROR_ACCESS_LOST,
        ));
        assert!(stream.retried && !stream.has_baseline);
        let fallback = stream.fallback_reason().unwrap();
        assert_eq!(fallback.stage, "empty_region");
        assert_eq!(fallback.trigger, Some(DXGI_ERROR_ACCESS_LOST.0));
        assert_eq!(
            stream
                .resolve(DxgiSample::Timeout, true, || Ok(pixel(3)))
                .unwrap(),
            StreamCaptureFrame::Changed(Arc::new(pixel(3)))
        );
        assert_eq!(
            stream
                .resolve(
                    DxgiSample::Pixels(pixel(3), Instant::now()),
                    true,
                    || panic!("verified pixels")
                )
                .unwrap(),
            StreamCaptureFrame::Unchanged
        );
    }

    #[test]
    fn pointer_only_cutoff_reads_once_and_deduplicates_even_after_an_idle_tick() {
        let mut stream = test_stream();
        stream
            .resolve(DxgiSample::PointerOnly, false, || Ok(pixel(1)))
            .unwrap();
        assert_eq!(
            stream
                .resolve(DxgiSample::PointerOnly, false, || panic!("unexpected read"))
                .unwrap(),
            StreamCaptureFrame::Unchanged
        );
        assert_eq!(
            stream
                .resolve(DxgiSample::PointerOnly, true, || Ok(pixel(2)))
                .unwrap(),
            StreamCaptureFrame::Changed(Arc::new(pixel(2)))
        );
        assert_eq!(
            stream
                .resolve(DxgiSample::PointerOnly, true, || Ok(pixel(2)))
                .unwrap(),
            StreamCaptureFrame::Unchanged
        );
        assert!(
            stream
                .resolve(DxgiSample::Timeout, true, || Err(
                    PlatformError::Unavailable("snapshot failed")
                ))
                .is_err()
        );
    }

    #[test]
    fn transient_gpu_stalls_keep_the_stream_and_verify_the_cutoff() {
        let mut stream = test_stream();
        let busy = ScrollFallback::error("map_staging", DXGI_ERROR_WAS_STILL_DRAWING);
        for i in 1..=2 {
            assert!(stream.transient_busy(busy));
            assert_eq!(
                stream
                    .resolve(DxgiSample::Busy, i == 2, || Ok(pixel(i)))
                    .unwrap(),
                StreamCaptureFrame::Changed(Arc::new(pixel(i)))
            );
            assert!(stream.fallback_reason().is_none());
        }
        stream
            .resolve(
                DxgiSample::Pixels(pixel(3), Instant::now()),
                false,
                || panic!(),
            )
            .unwrap();
        assert!(stream.transient_busy(busy));
        assert!(stream.transient_busy(busy));
        assert!(!stream.transient_busy(busy));
        stream.recover(busy);
        let fallback = stream.fallback_reason().unwrap();
        assert_eq!(fallback.stage, "map_staging");
        assert_eq!(fallback.code, Some(DXGI_ERROR_WAS_STILL_DRAWING.0));
    }

    #[test]
    fn busy_map_retries_until_success_cancellation_or_deadline() {
        let busy = || Err(DXGI_ERROR_WAS_STILL_DRAWING.into());
        let mut attempts = 0;
        map_with_retry(&|| false, || {
            attempts += 1;
            if attempts == 1 { busy() } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(attempts, 2);
        let stopped = std::cell::Cell::new(false);
        let err = map_with_retry(&|| stopped.get(), || {
            stopped.set(true);
            busy()
        })
        .unwrap_err();
        assert_eq!(err.code(), E_ABORT);
        assert_eq!(
            map_with_retry(&|| false, busy).unwrap_err().code(),
            DXGI_ERROR_WAS_STILL_DRAWING
        );
        assert_eq!(
            map_with_retry(&|| false, || Err(DXGI_ERROR_ACCESS_LOST.into()))
                .unwrap_err()
                .code(),
            DXGI_ERROR_ACCESS_LOST
        );
    }

    #[test]
    fn padded_rows_skip_padding_and_force_opaque_alpha() {
        let mut bytes = [
            1u8, 2, 3, 0, 4, 5, 6, 1, 99, 99, 99, 99, 7, 8, 9, 2, 10, 11, 12, 3,
        ];
        let mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: bytes.as_mut_ptr().cast(),
            RowPitch: 12,
            DepthPitch: 0,
        };
        assert_eq!(
            unsafe { mapped_rgba(&mapped, 2, 2) }.unwrap(),
            [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]
        );
    }

    #[test]
    fn fallback_preserves_the_previous_region_and_detects_single_pixel_changes() {
        let mut n = 0;
        let mut stream = StreamRegionCapturer {
            region: IntRect::new(0, 0, 1, 1),
            dxgi: None,
            gdi: Some(GdiRegionCapturer {
                capture: Box::new(move || {
                    n += 1;
                    Ok(CapturedFrame {
                        width: 1,
                        height: 1,
                        rgba: vec![n / 2, 0, 0, 255],
                    })
                }),
                last_start: None,
            }),
            previous: Some(Arc::new(pixel(0))),
            fallback: Some(ScrollFallback::reason("test_gdi")),
            busy_reads: 0,
            has_baseline: true,
            retried: true,
            present_at: Instant::now(),
        };
        assert_eq!(stream.backend_name(), "gdi");
        let before = Instant::now();
        assert_eq!(stream.next_frame(0).unwrap(), StreamCaptureFrame::Unchanged);
        assert!(stream.present_at() >= before);
        assert!(matches!(
            stream.next_frame(0).unwrap(),
            StreamCaptureFrame::Changed(_)
        ));
        assert_eq!(stream.next_frame(0).unwrap(), StreamCaptureFrame::Unchanged);
    }

    // A small, non-activating patch makes every sample identifiable even on an
    // otherwise idle desktop. No desktop pixels are persisted or printed.
    struct Marker(HWND);
    impl Drop for Marker {
        fn drop(&mut self) {
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }
    impl Marker {
        fn new() -> Self {
            unsafe {
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    windows_sys::w!("STATIC"),
                    std::ptr::null(),
                    WS_POPUP | WS_VISIBLE,
                    16,
                    16,
                    48,
                    48,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                assert!(!hwnd.is_null());
                UpdateWindow(hwnd);
                Self(hwnd)
            }
        }

        fn show(&self, level: u8) {
            unsafe {
                let dc = GetDC(self.0);
                assert!(!dc.is_null());
                let brush = GetStockObject(DC_BRUSH);
                SetDCBrushColor(dc, u32::from(level) * 0x010101);
                let rect = windows_sys::Win32::Foundation::RECT {
                    left: 0,
                    top: 0,
                    right: 48,
                    bottom: 48,
                };
                let filled = FillRect(dc, &rect, brush);
                ReleaseDC(self.0, dc);
                assert_ne!(filled, 0);
                assert_ne!(GdiFlush(), 0);
                assert_eq!(DwmFlush(), 0);
            }
        }
    }

    fn handles() -> [u32; 3] {
        unsafe {
            let process = GetCurrentProcess();
            let mut count = 0;
            assert_ne!(GetProcessHandleCount(process, &mut count), 0);
            [
                count,
                GetGuiResources(process, GR_GDIOBJECTS),
                GetGuiResources(process, GR_USEROBJECTS),
            ]
        }
    }

    fn measure(marker: &Marker, stream: &mut StreamRegionCapturer, level: u8) -> Duration {
        marker.show(level);
        let start = Instant::now();
        loop {
            // Compare ready frames without adding the fallback polling interval.
            let sample = stream.next_frame(0).unwrap();
            let elapsed = start.elapsed();
            assert!(
                elapsed < Duration::from_secs(2),
                "desktop marker not observed"
            );
            if let StreamCaptureFrame::Changed(frame) = sample {
                assert_eq!((frame.width, frame.height), (640, 800));
                let index = 4 * (32 * 640 + 32);
                if frame.rgba[index..index + 3]
                    .iter()
                    .all(|v| v.abs_diff(level) <= 2)
                {
                    return elapsed;
                }
            }
            std::thread::yield_now();
        }
    }

    #[test]
    #[ignore = "interactive Windows desktop, run alone in release mode"]
    fn live_desktop_dxgi_vs_gdi() {
        crate::enable_per_monitor_dpi_awareness();
        let (w, h) = PlatformBundle.capture_primary_size().unwrap();
        assert!(w >= 640 && h >= 800);
        let region = IntRect::new(0, 0, 640, 800);
        let marker = Marker::new();
        marker.show(80);
        std::thread::sleep(Duration::from_millis(120));
        {
            // A stable marker must be visible on the very first frame,
            // even if duplication initially reports only the pointer.
            let mut fresh = PlatformBundle.stream_region_capturer(region).unwrap();
            assert_eq!(
                fresh.backend_name(),
                "dxgi",
                "{:?}",
                fresh.fallback_reason()
            );
            let StreamCaptureFrame::Changed(first) = fresh.next_frame(250).unwrap() else {
                panic!("no initial desktop frame");
            };
            assert!(first.rgba[4 * (32 * 640 + 32)].abs_diff(80) <= 2);
        }
        for backend in ["dxgi", "gdi"] {
            let open = || {
                let capture = if backend == "dxgi" {
                    PlatformBundle.stream_region_capturer(region)
                } else {
                    StreamRegionCapturer::open(region, Err(ScrollFallback::reason("test_gdi")))
                }
                .unwrap();
                assert_eq!(capture.backend_name(), backend);
                capture
            };
            // Warm driver and process-wide initialization before counting
            // resources owned by one complete, independent capture session.
            measure(&marker, &mut open(), 16);
            let before = handles();
            let mut stream = open();
            measure(&marker, &mut stream, 24);
            let mut times: Vec<_> = (0..30)
                .map(|i| measure(&marker, &mut stream, 32 + i * 7))
                .collect();
            assert_eq!(
                stream.backend_name(),
                backend,
                "{:?}",
                stream.fallback_reason()
            );
            drop(stream);
            let after = handles();
            times.sort_unstable();
            // Nearest ranks ceil(0.50 * 30) and ceil(0.95 * 30).
            eprintln!(
                "backend={backend} 640x800 n={} p50_ms={:.3} p95_ms={:.3} handles(kernel,gdi,user)={before:?}->{after:?}",
                times.len(),
                times[14].as_secs_f64() * 1000.,
                times[28].as_secs_f64() * 1000.
            );
            assert_eq!(after, before, "handles after dropping {backend}");
        }

        // Inject the error codes without switching desktops. Recreate the
        // real duplication once, then read a new desktop marker through GDI.
        let mut stream = PlatformBundle.stream_region_capturer(region).unwrap();
        assert_eq!(stream.backend_name(), "dxgi");
        measure(&marker, &mut stream, 160);
        stream.recover(ScrollFallback::error(
            "acquire_frame",
            DXGI_ERROR_ACCESS_LOST,
        ));
        assert_eq!(stream.backend_name(), "dxgi");
        measure(&marker, &mut stream, 120);
        stream.recover(ScrollFallback::error(
            "acquire_frame",
            DXGI_ERROR_INVALID_CALL,
        ));
        measure(&marker, &mut stream, 80);
        assert_eq!(stream.backend_name(), "gdi");
    }
}
