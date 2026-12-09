use crate::PlatformError;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HotkeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: HotkeyModifiers,
    pub key_name: String,
    pub virtual_key: u32,
}

pub fn parse_hotkey(text: &str) -> Result<HotkeySpec, PlatformError> {
    let invalid = || PlatformError::Unavailable("快捷键需要一个有效按键，修饰键不能重复");
    let mut m = HotkeyModifiers::default();
    let mut key = None;
    for token in text.split('+').map(|s| s.trim().to_ascii_uppercase()) {
        let modifier = match token.as_str() {
            #[cfg(target_os = "macos")]
            "CMD" | "COMMAND" => Some(&mut m.win),
            #[cfg(target_os = "macos")]
            "OPTION" => Some(&mut m.alt),
            "CTRL" | "CONTROL" => Some(&mut m.ctrl),
            "ALT" => Some(&mut m.alt),
            "SHIFT" => Some(&mut m.shift),
            "WIN" | "SUPER" | "META" => Some(&mut m.win),
            _ => None,
        };
        if let Some(flag) = modifier {
            if *flag {
                return Err(invalid());
            }
            *flag = true;
        } else {
            if key.is_some() {
                return Err(invalid());
            }
            key = Some(match token.as_str() {
                s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                    (token.clone(), u32::from(s.as_bytes()[0]))
                }
                s if s.starts_with('F') => {
                    let n = s[1..]
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=24).contains(n))
                        .ok_or_else(invalid)?;
                    (format!("F{n}"), 0x6f + n)
                }
                s => {
                    let (name, vk) = match s {
                        "PRINTSCREEN" | "PRTSC" => ("PrintScreen", 0x2c),
                        "SPACE" => ("Space", 0x20),
                        "INSERT" => ("Insert", 0x2d),
                        "DELETE" => ("Delete", 0x2e),
                        "BACKSPACE" => ("Backspace", 0x08),
                        "HOME" => ("Home", 0x24),
                        "END" => ("End", 0x23),
                        "PAGEUP" => ("PageUp", 0x21),
                        "PAGEDOWN" => ("PageDown", 0x22),
                        "TAB" => ("Tab", 9),
                        "LEFT" => ("Left", 0x25),
                        "UP" => ("Up", 0x26),
                        "RIGHT" => ("Right", 0x27),
                        "DOWN" => ("Down", 0x28),
                        _ => return Err(invalid()),
                    };
                    (name.into(), vk)
                }
            });
        }
    }
    let (key_name, virtual_key) = key.ok_or_else(invalid)?;
    Ok(HotkeySpec {
        modifiers: m,
        key_name,
        virtual_key,
    })
}
pub fn format_hotkey(spec: &HotkeySpec) -> String {
    let m = spec.modifiers;
    let mut names = Vec::new();
    for (enabled, name) in [
        (m.ctrl, "Ctrl"),
        (m.alt, "Alt"),
        (m.shift, "Shift"),
        (m.win, "Win"),
    ] {
        if enabled {
            names.push(name)
        }
    }
    names.push(&spec.key_name);
    names.join("+")
}
pub type HotkeyCallback = Arc<dyn Fn(u32) + Send + Sync>;

#[derive(Default)]
pub struct GlobalHotkeyHost {
    #[cfg(target_os = "macos")]
    workers: std::collections::HashMap<u32, crate::macos::hotkey::Registration>,
    #[cfg(target_os = "linux")]
    workers: std::collections::HashMap<u32, crate::linux::hotkey::Registration>,
    #[cfg(target_os = "windows")]
    worker: Option<crate::win::hotkey::Worker>,
}
impl GlobalHotkeyHost {
    pub fn register(
        &mut self,
        id: u32,
        shortcut: &str,
        on_trigger: HotkeyCallback,
    ) -> Result<(), PlatformError> {
        let spec = parse_hotkey(shortcut)?;
        #[cfg(target_os = "windows")]
        {
            if self.worker.is_none() {
                self.worker = Some(crate::win::hotkey::Worker::start()?);
            }
            self.worker.as_ref().unwrap().register(id, spec, on_trigger)
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            #[cfg(target_os = "linux")]
            use crate::linux::hotkey::Registration;
            #[cfg(target_os = "macos")]
            use crate::macos::hotkey::Registration;
            self.workers.remove(&id);
            let worker = Registration::bind(id, spec, on_trigger)?;
            self.workers.insert(id, worker);
            Ok(())
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (id, spec, on_trigger);
            Err(PlatformError::Unsupported("全局热键将在 M5/M6 接入"))
        }
    }
    pub fn unregister_all(&mut self) {
        #[cfg(target_os = "windows")]
        drop(self.worker.take());
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.workers.clear();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcut_roundtrip() {
        for (input, label) in [
            ("shift+ctrl+q", "Ctrl+Shift+Q"),
            ("Alt+A", "Alt+A"),
            ("super+F24", "Win+F24"),
            ("F1", "F1"),
            ("PrintScreen", "PrintScreen"),
            ("CTRL+9", "Ctrl+9"),
            ("Space", "Space"),
        ] {
            let key = parse_hotkey(input).unwrap();
            assert_eq!(format_hotkey(&key), label);
            assert_eq!(parse_hotkey(label).unwrap(), key);
        }
        for bad in [
            "",
            "ctrl",
            "Ctrl++A",
            "shift+Shift+B",
            "Q+A",
            "F25",
            "Alt+foo",
        ] {
            assert!(parse_hotkey(bad).is_err());
        }
    }
    #[cfg(target_os = "windows")]
    #[test]
    fn another_thread_can_reclaim_released_registration() {
        let mut a = GlobalHotkeyHost::default();
        let mut b = GlobalHotkeyHost::default();
        let shortcut = "Ctrl+Alt+Shift+F20";
        a.register(33, shortcut, Arc::new(|_| {})).unwrap();
        assert!(b.register(33, shortcut, Arc::new(|_| {})).is_err());
        a.unregister_all();
        b.register(33, shortcut, Arc::new(|_| {})).unwrap();
        drop(b);
        a.register(33, shortcut, Arc::new(|_| {})).unwrap();
    }
}
