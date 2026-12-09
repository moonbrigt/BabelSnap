use bs_platform::PlatformError;

pub(crate) fn shortcut(text: &str) -> Result<String, PlatformError> {
    if text.is_empty() {
        Ok(String::new())
    } else {
        let (prefix, last) = text
            .rsplit_once('+')
            .map_or(("", text), |(p, k)| (&text[..p.len() + 1], k));
        let name = match last.chars().next() {
            Some(c @ '\u{f704}'..='\u{f71b}') => format!("F{}", c as u32 - 0xf704 + 1),
            Some('\u{f731}') => "PrintScreen".into(),
            Some(' ') => "Space".into(),
            Some('\u{f700}') => "Up".into(),
            Some('\u{f701}') => "Down".into(),
            Some('\u{f702}') => "Left".into(),
            Some('\u{f703}') => "Right".into(),
            Some('\u{7f}') => "Delete".into(),
            Some('\u{8}') => "Backspace".into(),
            Some('\u{f727}') => "Insert".into(),
            Some('\u{f729}') => "Home".into(),
            Some('\u{f72b}') => "End".into(),
            Some('\u{f72c}') => "PageUp".into(),
            Some('\u{f72d}') => "PageDown".into(),
            _ => last.into(),
        };
        bs_platform::parse_hotkey(&format!("{prefix}{name}"))
            .map(|spec| bs_platform::format_hotkey(&spec))
    }
}
