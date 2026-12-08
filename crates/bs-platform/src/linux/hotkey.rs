use super::{
    portal::Shortcut,
    x11::{self, Desktop, Result, xerr},
};
use crate::{HotkeyCallback, HotkeySpec, PlatformError};
use x11rb::{
    connection::Connection,
    protocol::{Event, xproto::*},
};

pub(crate) enum Registration {
    X11 { _worker: x11::Worker },
    Portal { _shortcut: Shortcut },
}
fn keysym(s: &HotkeySpec) -> u32 {
    match s.virtual_key {
        0x70..=0x87 => 0xffbe + s.virtual_key - 0x70,
        0x41..=0x5a => s.virtual_key + 32,
        9 => 0xff09,
        0x21 => 0xff55,
        0x22 => 0xff56,
        0x23 => 0xff57,
        0x24 => 0xff50,
        0x25..=0x28 => 0xff51 + s.virtual_key - 0x25,
        0x2c => 0xff61,
        0x2d => 0xff63,
        0x2e => 0xffff,
        k => k,
    }
}
impl Registration {
    pub fn bind(id: u32, spec: HotkeySpec, callback: HotkeyCallback) -> Result<Self> {
        let Ok(x) = Desktop::connect() else {
            return Ok(Self::Portal {
                _shortcut: Shortcut::bind(id, &spec, callback)?,
            });
        };
        let setup = x.conn.setup();
        let mapping = x
            .conn
            .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        let sym = keysym(&spec);
        let code = mapping
            .keysyms
            .chunks_exact(mapping.keysyms_per_keycode.max(1) as _)
            .position(|keys| keys.contains(&sym))
            .map(|i| setup.min_keycode + i as u8)
            .ok_or(PlatformError::Unavailable("当前 X11 键盘布局没有此按键"))?;
        let m = spec.modifiers;
        let mut mods = ModMask::default();
        for (set, flag) in [
            (m.ctrl, ModMask::CONTROL),
            (m.alt, ModMask::M1),
            (m.shift, ModMask::SHIFT),
            (m.win, ModMask::M4),
        ] {
            if set {
                mods |= flag;
            }
        }
        for extra in [
            ModMask::default(),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ] {
            x.conn
                .grab_key(
                    false,
                    x.root(),
                    mods | extra,
                    code,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .map_err(xerr)?
                .check()
                .map_err(|_| PlatformError::Unavailable("全局快捷键被占用或无法注册"))?;
        }
        let worker = x11::Worker::start(
            "x11-hotkey",
            x,
            move |_, event| {
                if let Event::KeyPress(e) = event
                    && e.detail == code
                {
                    callback(id);
                }
            },
            move |x| {
                if let Ok(cookie) = x.conn.ungrab_key(code, x.root(), ModMask::ANY) {
                    let _ = cookie.check();
                }
            },
        )?;
        Ok(Self::X11 { _worker: worker })
    }
}
