use super::*;

const SIZE: i32 = 25;
const CENTER: i32 = SIZE / 2;
const DARK: u32 = 0xff18_181b;

fn core(x: i32, y: i32) -> bool {
    ((CENTER - 1..=CENTER).contains(&x) && (1..SIZE - 1).contains(&y))
        || ((CENTER - 1..=CENTER).contains(&y) && (1..SIZE - 1).contains(&x))
}

pub(in crate::capture) fn capture_cursor() -> HCURSOR {
    // Windows retains the class cursor. Keep the single owned handle for the process lifetime.
    static CURSOR: OnceLock<usize> = OnceLock::new();
    *CURSOR.get_or_init(|| unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE,
                biHeight: -SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let color = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if color.is_null() {
            return LoadCursorW(null_mut(), IDC_CROSS) as usize;
        }
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (SIZE * SIZE) as usize);
        let mut mask_bits = [0u8; 4 * SIZE as usize];
        for y in 0..SIZE {
            for x in 0..SIZE {
                let value = if core(x, y) {
                    DARK
                } else if (-1..=1).any(|dx| (-1..=1).any(|dy| core(x + dx, y + dy))) {
                    u32::MAX
                } else {
                    mask_bits[(y * 4 + x / 8) as usize] |= 0x80 >> (x % 8);
                    0
                };
                pixels[(y * SIZE + x) as usize] = value;
            }
        }
        let mask = CreateBitmap(SIZE, SIZE, 1, 1, mask_bits.as_ptr().cast());
        let mut cursor = null_mut();
        if !mask.is_null() {
            cursor = CreateIconIndirect(&ICONINFO {
                fIcon: 0,
                xHotspot: CENTER as _,
                yHotspot: CENTER as _,
                hbmColor: color,
                hbmMask: mask,
            });
            DeleteObject(mask);
        }
        DeleteObject(color);
        if cursor.is_null() {
            LoadCursorW(null_mut(), IDC_CROSS) as usize
        } else {
            cursor as usize
        }
    }) as HCURSOR
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_has_center_hotspot_and_opaque_outlined_arms() {
        unsafe {
            let cursor = capture_cursor();
            assert!(!cursor.is_null());
            assert_eq!(cursor, capture_cursor());
            let mut info = ICONINFO::default();
            assert_ne!(GetIconInfo(cursor, &mut info), 0);
            assert_eq!((info.fIcon, info.xHotspot, info.yHotspot), (0, 12, 12));
            let mut bitmap = BITMAP::default();
            assert_ne!(
                GetObjectW(
                    info.hbmColor,
                    size_of::<BITMAP>() as _,
                    (&raw mut bitmap).cast()
                ),
                0
            );
            assert_eq!(
                (bitmap.bmWidth, bitmap.bmHeight, bitmap.bmBitsPixel),
                (SIZE, SIZE, 32)
            );
            let mut pixels = [0u32; (SIZE * SIZE) as usize];
            assert_eq!(
                GetBitmapBits(
                    info.hbmColor,
                    size_of_val(&pixels) as _,
                    pixels.as_mut_ptr().cast()
                ),
                size_of_val(&pixels) as i32
            );
            assert!(pixels.contains(&DARK) && pixels.contains(&u32::MAX) && pixels.contains(&0));
            DeleteObject(info.hbmColor);
            DeleteObject(info.hbmMask);
        }
    }
}
