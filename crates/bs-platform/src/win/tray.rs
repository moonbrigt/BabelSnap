use std::{
    io,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
        },
        WindowsAndMessaging::*,
    },
};

use crate::{PlatformError, TrayCommand, TrayConfig, TrayHandle};

const CLASS: *const u16 = windows_sys::w!("BabelSnapV2TrayWindow");
const ICON_EVENT: u32 = WM_APP + 1;
const UPDATE_TOOLTIP: u32 = WM_APP + 2;
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

struct Shared {
    tooltip: Mutex<String>,
    english: AtomicBool,
    active: AtomicBool,
}

struct WindowState {
    icon: HICON,
    taskbar_created: u32,
    menu_open: std::cell::Cell<bool>,
    shared: Arc<Shared>,
    on_command: Arc<dyn Fn(TrayCommand) + Send + Sync>,
}

struct Tray {
    // The HWND is used only for thread-safe PostMessageW; its owner joins before destruction.
    window: isize,
    shared: Arc<Shared>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TrayHandle for Tray {
    fn set_tooltip(&self, text: &str) -> Result<(), PlatformError> {
        *self
            .shared
            .tooltip
            .lock()
            .expect("tray tooltip lock poisoned") = text.into();
        // SAFETY: the HWND belongs to the tray thread. The message carries no pointers.
        if unsafe { PostMessageW(self.window as HWND, UPDATE_TOOLTIP, 0, 0) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }

    fn set_language(&self, english: bool) -> Result<(), PlatformError> {
        self.shared.english.store(english, Ordering::Relaxed);
        Ok(())
    }

    fn is_supported(&self) -> bool {
        self.shared.active.load(Ordering::Acquire)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: the tray thread owns the window and handles its destruction.
        unsafe { PostMessageW(self.window as HWND, WM_CLOSE, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) fn start_tray(
    config: TrayConfig,
    on_command: Arc<dyn Fn(TrayCommand) + Send + Sync>,
) -> Result<Option<Box<dyn TrayHandle>>, PlatformError> {
    let shared = Arc::new(Shared {
        tooltip: Mutex::new(config.tooltip),
        english: AtomicBool::new(config.english),
        active: AtomicBool::new(false),
    });
    let (ready, startup) = mpsc::sync_channel(1);
    let thread_shared = shared.clone();
    let thread = thread::Builder::new()
        .name("babelsnap-tray".into())
        .spawn(move || {
            // SAFETY: this thread creates, dispatches messages to, and destroys its windows and icon.
            unsafe { run(&config.icon_ico, thread_shared, on_command, &ready) };
        })?;
    match startup.recv() {
        Ok(Ok(window)) => Ok(Some(Box::new(Tray {
            window,
            shared,
            thread: Some(thread),
        }))),
        result => {
            let _ = thread.join();
            match result {
                Ok(Err(PlatformError::Unsupported(_))) => Ok(None),
                Ok(Err(error)) => Err(error),
                _ => Err(PlatformError::Unavailable(
                    "Windows tray thread stopped during initialization",
                )),
            }
        }
    }
}

unsafe fn run(
    ico: &[u8],
    shared: Arc<Shared>,
    on_command: Arc<dyn Fn(TrayCommand) + Send + Sync>,
    ready: &mpsc::SyncSender<Result<isize, PlatformError>>,
) {
    let Some(image) = icon_resource(ico) else {
        let _ = ready.send(Err(PlatformError::Unavailable("Invalid Windows tray icon")));
        return;
    };
    // The ICO directory can point at unaligned bytes, but Win32 requires DWORD alignment.
    let aligned: Vec<u32> = image
        .chunks(4)
        .map(|chunk| {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            u32::from_ne_bytes(word)
        })
        .collect();
    // SAFETY: the tray thread owns these objects. The state lives until the window is destroyed.
    unsafe {
        let icon = CreateIconFromResourceEx(
            aligned.as_ptr().cast(),
            image.len() as u32,
            1,
            0x0003_0000,
            0,
            0,
            0,
        );
        if icon.is_null() {
            let _ = ready.send(Err(io::Error::last_os_error().into()));
            return;
        }
        let module = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            let error = io::Error::last_os_error();
            DestroyIcon(icon);
            let _ = ready.send(Err(error.into()));
            return;
        }
        let state = WindowState {
            icon,
            taskbar_created: RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")),
            menu_open: std::cell::Cell::new(false),
            shared,
            on_command,
        };
        // Explorer broadcasts TaskbarCreated only to top-level windows. WS_EX_TOOLWINDOW
        // keeps this hidden message receiver out of task switching and the taskbar.
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            CLASS,
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            module,
            (&raw const state).cast(),
        );
        if window.is_null() {
            let _ = ready.send(Err(io::Error::last_os_error().into()));
        } else {
            if add_icon(window, &state) {
                if ready.send(Ok(window as isize)).is_ok() {
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            } else {
                let _ = ready.send(Err(PlatformError::Unsupported("Windows notification area")));
            }
            if IsWindow(window) != 0 {
                DestroyWindow(window);
            }
        }
        UnregisterClassW(CLASS, module);
        DestroyIcon(icon);
    }
}

fn icon_resource(ico: &[u8]) -> Option<&[u8]> {
    if ico.get(..4)? != [0, 0, 1, 0] {
        return None;
    }
    let count = u16::from_le_bytes(ico.get(4..6)?.try_into().ok()?) as usize;
    let directory = ico.get(6..6 + 16 * count)?;
    let image = directory.as_chunks::<16>().0.iter().min_by_key(|entry| {
        i32::from(entry[0]).abs_diff(32) + if entry[0] == 0 { 256 } else { 0 }
    })?;
    let size = u32::from_le_bytes(image[8..12].try_into().ok()?) as usize;
    let offset = u32::from_le_bytes(image[12..16].try_into().ok()?) as usize;
    ico.get(offset..offset.checked_add(size)?)
}

fn icon_data(hwnd: HWND, state: &WindowState) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: ICON_EVENT,
        hIcon: state.icon,
        ..Default::default()
    };
    let tooltip = state
        .shared
        .tooltip
        .lock()
        .expect("tray tooltip lock poisoned");
    let max = data.szTip.len() - 1;
    for (target, unit) in data.szTip[..max].iter_mut().zip(tooltip.encode_utf16()) {
        *target = unit;
    }
    if matches!(data.szTip[max - 1], 0xd800..=0xdbff) {
        data.szTip[max - 1] = 0;
    }
    data
}

unsafe fn add_icon(hwnd: HWND, state: &WindowState) -> bool {
    let mut data = icon_data(hwnd, state);
    // SAFETY: hwnd is live and data is a fully initialized NOTIFYICONDATAW.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
    if added {
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: same live icon as the successful NIM_ADD.
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    }
    state.shared.active.store(added, Ordering::Release);
    added
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: WM_NCCREATE provides a valid CREATESTRUCTW with our WindowState pointer.
    // The state stays alive through WM_DESTROY, and shared access permits menu reentrancy.
    unsafe {
        if message == WM_NCCREATE {
            let creation = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, creation.lpCreateParams as isize);
        }
        let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState).as_ref();
        if let Some(state) = state {
            if state.taskbar_created != 0 && message == state.taskbar_created {
                if !add_icon(hwnd, state) {
                    (state.on_command)(TrayCommand::OpenWindow);
                }
                return 0;
            }
            match message {
                ICON_EVENT => {
                    match (lparam as u32) & 0xffff {
                        NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            (state.on_command)(TrayCommand::OpenWindow);
                        }
                        WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd, state),
                        _ => {}
                    }
                    return 0;
                }
                UPDATE_TOOLTIP => {
                    Shell_NotifyIconW(NIM_MODIFY, &icon_data(hwnd, state));
                    return 0;
                }
                // The main Slint HWND may be gone when the app is in the tray.
                WM_QUERYENDSESSION => return 1,
                WM_ENDSESSION => {
                    if wparam != 0 {
                        (state.on_command)(TrayCommand::Quit);
                    }
                    return 0;
                }
                WM_CLOSE => {
                    if state.menu_open.get() {
                        EndMenu();
                        PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    } else {
                        DestroyWindow(hwnd);
                    }
                    return 0;
                }
                WM_DESTROY => {
                    Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd, state));
                    state.shared.active.store(false, Ordering::Release);
                    PostQuitMessage(0);
                    return 0;
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

unsafe fn show_menu(hwnd: HWND, state: &WindowState) {
    if state.menu_open.replace(true) {
        return;
    }
    // SAFETY: this runs on hwnd's owning thread and destroys the menu before returning.
    let selected = unsafe {
        let menu = CreatePopupMenu();
        let mut selected = 0;
        if !menu.is_null() {
            let english = state.shared.english.load(Ordering::Relaxed);
            for command in TrayCommand::ALL {
                let label: Vec<u16> = command.label(english).encode_utf16().chain([0]).collect();
                AppendMenuW(menu, MF_STRING, command as usize, label.as_ptr());
            }
            let mut cursor = POINT::default();
            if GetCursorPos(&mut cursor) != 0 {
                SetForegroundWindow(hwnd);
                selected = TrackPopupMenuEx(
                    menu,
                    TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                    cursor.x,
                    cursor.y,
                    hwnd,
                    null(),
                );
                PostMessageW(hwnd, WM_NULL, 0, 0);
            }
            DestroyMenu(menu);
        }
        selected
    };
    state.menu_open.set(false);
    if let Some(command) = TrayCommand::ALL
        .into_iter()
        .find(|command| *command as i32 == selected)
    {
        (state.on_command)(command);
    }
}
