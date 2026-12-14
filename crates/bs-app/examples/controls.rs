//! Isolated component preview. Run with `cargo run -p bs-app --example controls`.

#![cfg_attr(windows, windows_subsystem = "windows")]

use slint::ComponentHandle;

slint::slint! {
    #[edition = "1.19"]
    export { I18n } from "ui/theme.slint";
    export { Preview as ControlsWindow } from "examples/controls/preview.slint";
}

fn preview() -> Result<ControlsWindow, slint::PlatformError> {
    let ui = ControlsWindow::new()?;
    ui.on_matches(|name, query| name.contains(query.trim()));
    Ok(ui)
}

fn main() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .renderer_name("software".into())
        .select()?;
    let ui = preview()?;
    ui.global::<I18n>()
        .set_english(std::env::args_os().any(|arg| arg == "--english"));
    ui.on_copy(|text| {
        arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.set_text(text.as_str()))
            .is_ok()
    });
    ui.run()
}

#[cfg(test)]
#[path = "controls/tests.rs"]
mod tests;
