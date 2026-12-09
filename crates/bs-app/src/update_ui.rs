use bs_core::update::InstallKind;
use bs_providers::{DownloadProgress, UpdateCheckOutcome};

use crate::{
    MainWindow, UpdatePhase, UpdateState,
    commands::Command,
    controller::GeneralChange,
    ui_bridge::Bridge,
    update::{Action, UpdateEvent},
};

impl Bridge {
    pub(crate) fn bind_updates(self: &std::rc::Rc<Self>, ui: &MainWindow) {
        ui.on_auto_check_updates(self.listen(|b, ui, enabled| {
            b.send(
                ui,
                Command::General(GeneralChange::AutoCheckUpdates(enabled)),
            );
        }));
        ui.on_check_update(self.listen0(|b, ui| b.send(ui, Command::Update(Action::Check))));
        ui.on_show_update(self.listen0(|b, ui| b.send(ui, Command::Update(Action::Show))));
        ui.on_ignore_update(self.listen0(|b, ui| b.send(ui, Command::Update(Action::Ignore))));
        ui.on_download_update(self.listen0(|b, ui| {
            ui.set_update_close_on_cancel(false);
            ui.set_update_transfer("".into());
            ui.set_update_progress(0.0);
            ui.set_update_phase(UpdatePhase::Downloading);
            b.send(ui, Command::Update(Action::Download));
        }));
        ui.on_open_update_page(
            self.listen0(|b, ui| b.send(ui, Command::Update(Action::OpenRelease))),
        );
        ui.on_cancel_update(self.listen0(cancel));
        ui.on_dismiss_update(self.listen0(|b, ui| match ui.get_update_phase() {
            UpdatePhase::Downloading | UpdatePhase::Verifying => {
                ui.set_update_close_on_cancel(true);
                cancel(b, ui);
            }
            UpdatePhase::Cancelling => ui.set_update_close_on_cancel(true),
            UpdatePhase::Ready | UpdatePhase::Error => ui.set_update_open(false),
            UpdatePhase::Applying => {}
        }));
    }
}

fn cancel(bridge: &Bridge, ui: &MainWindow) {
    ui.set_update_phase(UpdatePhase::Cancelling);
    bridge.send(ui, Command::Update(Action::Cancel));
}

pub(crate) fn paint(ui: &MainWindow, event: UpdateEvent) {
    match event {
        UpdateEvent::Checking => ui.set_update_checking(true),
        UpdateEvent::Checked(outcome) => {
            ui.set_update_checking(false);
            ui.set_update_state(match outcome {
                UpdateCheckOutcome::Available(_) => UpdateState::Idle,
                UpdateCheckOutcome::UpToDate => UpdateState::Current,
                UpdateCheckOutcome::NoReleasePublished => UpdateState::NoRelease,
                UpdateCheckOutcome::Unavailable => UpdateState::Unavailable,
            });
        }
        UpdateEvent::Badge(version) => {
            ui.set_update_available(version.is_some());
            ui.set_update_available_version(version.unwrap_or_default().into());
        }
        UpdateEvent::Show(release, kind) => {
            ui.set_update_version(release.tag.as_str().into());
            ui.set_update_notes(release.notes.as_str().into());
            ui.set_update_setup(kind == InstallKind::Setup);
            ui.set_update_phase(UpdatePhase::Ready);
            ui.set_update_open(true);
        }
        UpdateEvent::Progress(progress) if ui.get_update_phase() != UpdatePhase::Cancelling => {
            match progress {
                DownloadProgress::Bytes(bytes, total) => {
                    let mb = bytes as f64 / 1_000_000.0;
                    let (fraction, transfer) = total.filter(|&n| n > 0).map_or_else(
                        || (0.0, format!("{mb:.1} MB")),
                        |total| {
                            let fraction = (bytes as f64 / total as f64).clamp(0.0, 1.0);
                            (
                                fraction,
                                format!(
                                    "{:.0}%  ·  {mb:.1} / {:.1} MB",
                                    fraction * 100.0,
                                    total as f64 / 1_000_000.0
                                ),
                            )
                        },
                    );
                    ui.set_update_progress(fraction as f32);
                    ui.set_update_transfer(transfer.into());
                    ui.set_update_phase(UpdatePhase::Downloading);
                }
                DownloadProgress::Verifying(_) => ui.set_update_phase(UpdatePhase::Verifying),
            }
        }
        UpdateEvent::Applying => ui.set_update_phase(UpdatePhase::Applying),
        UpdateEvent::Error(error) => {
            ui.set_update_error(error.into());
            ui.set_update_phase(UpdatePhase::Error);
        }
        UpdateEvent::Cancelled => {
            if ui.get_update_close_on_cancel() {
                ui.set_update_open(false);
            }
            ui.set_update_phase(UpdatePhase::Ready);
        }
        UpdateEvent::Close => ui.set_update_open(false),
        UpdateEvent::Progress(_) | UpdateEvent::Exit => {}
    }
}
