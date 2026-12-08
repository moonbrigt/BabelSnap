use SelectionInput::*;
use SelectionTriggerMode::*;
use bs_core::{selection::*, *};

fn event(
    machine: &mut SelectionTriggerStateMachine,
    settings: &SelectionSettings,
    input: SelectionInput,
    x: i32,
    t: u64,
    process: &str,
) -> Option<SelectionAction> {
    machine.handle(
        settings,
        &ForegroundAppInfo {
            pid: 1,
            process_name: process.into(),
            display_name: "Text Editor".into(),
            window_title: "Document".into(),
        },
        input,
        IntPoint::new(x, 0),
        t,
    )
}
#[test]
fn selection_modes_and_click_boundaries() {
    for (mode, kind) in [
        (HoldModifierDrag, ActionKind::Translate),
        (SelectionHoverIcon, ActionKind::Hover),
        (AutoOnSelect, ActionKind::Translate),
    ] {
        let s = SelectionSettings {
            mode,
            ..Default::default()
        };
        let mut m = SelectionTriggerStateMachine::default();
        let mut click = |x, end, t| {
            event(&mut m, &s, Down, x, t, "Editor");
            event(&mut m, &s, Up { held: true }, end, t, "editor").map(|a| a.kind)
        };
        assert_eq!(click(0, 7, 0), None);
        assert_eq!(click(13, 13, 400), Some(kind));
        assert_eq!(click(0, 0, 401), None);
        assert_eq!(click(0, 0, 802), None);
        assert_eq!(click(7, 7, 803), None);
        assert_eq!(click(0, 8, 804), Some(kind));
    }
    let mut m = SelectionTriggerStateMachine::default();
    let s = SelectionSettings {
        mode: SelectThenHotkey,
        ..Default::default()
    };
    event(&mut m, &s, Down, 0, 0, "editor");
    assert!(event(&mut m, &s, Up { held: true }, 10, 1, "editor").is_none());
    assert_eq!(
        event(&mut m, &s, Hotkey, 22, 3, "editor")
            .unwrap()
            .position
            .x,
        22
    );
}
#[test]
fn modifier_release_grace_before_and_after_mouseup() {
    let s = SelectionSettings::default();
    for after in [false, true] {
        for delay in [0, 120, 121, 250, 251] {
            let mut m = SelectionTriggerStateMachine::default();
            event(&mut m, &s, Down, 0, 0, "editor");
            let up = Up { held: false };
            let release = Released(HoldModifier::Ctrl);
            let (a, b) = if after { (up, release) } else { (release, up) };
            assert!(event(&mut m, &s, a, 8, 10, "editor").is_none());
            assert_eq!(
                event(&mut m, &s, b, 8, 10 + delay, "editor").is_some(),
                delay <= 250
            );
        }
    }
}
#[test]
fn double_copy_requires_recent_same_process_and_resets_when_blocked() {
    let mut s = SelectionSettings {
        mode: DoubleCtrlC,
        blacklisted_processes: vec!["微信".into()],
        ..Default::default()
    };
    let mut m = SelectionTriggerStateMachine::default();
    for (t, p, direct) in [
        (0, "a", false),
        (1, "b", false),
        (402, "b", false),
        (802, "B", true),
        (803, "a", false),
        (804, "WeChat.exe", false),
        (805, "a", false),
    ] {
        assert_eq!(
            event(&mut m, &s, Copy, 5, t, p).is_some_and(|a| a.kind == ActionKind::DirectCopy),
            direct
        );
    }
    s.mode = SelectThenHotkey;
    for p in ["bs-app.EXE", " BabelSnap ", "Weixin"] {
        assert!(event(&mut m, &s, Hotkey, 0, 0, p).is_none());
    }
    for key in ["editor", "document"] {
        s.blacklisted_processes = vec![key.into()];
        assert!(event(&mut m, &s, Hotkey, 0, 0, "test").is_none());
    }
    s.is_paused = true;
    s.blacklisted_processes.clear();
    assert!(event(&mut m, &s, Hotkey, 0, 0, "test").is_none());
}

#[test]
fn modifier_must_match_and_click_requires_same_process() {
    let s = SelectionSettings {
        hold_modifier: HoldModifier::Shift,
        ..Default::default()
    };
    let mut m = SelectionTriggerStateMachine::default();
    event(&mut m, &s, Down, 0, 0, "editor");
    event(&mut m, &s, Released(HoldModifier::Ctrl), 1, 5, "editor");
    assert!(event(&mut m, &s, Up { held: false }, 8, 6, "editor").is_none());
    assert!(event(&mut m, &s, Released(HoldModifier::Alt), 8, 7, "editor").is_none());
    assert!(event(&mut m, &s, Released(HoldModifier::Shift), 8, 7, "other").is_none());
    for (p, t) in [("first", 10), ("second", 11)] {
        event(&mut m, &s, Down, 0, t, p);
        assert!(event(&mut m, &s, Up { held: true }, 0, t, p).is_none());
    }
}

#[test]
fn double_copy_does_not_pair_two_instances_of_the_same_executable() {
    let mut machine = SelectionTriggerStateMachine::default();
    let settings = SelectionSettings {
        mode: DoubleCtrlC,
        ..Default::default()
    };
    for (time, pid, expected) in [(0, 10, false), (1, 11, false), (2, 11, true)] {
        let app = ForegroundAppInfo {
            pid,
            process_name: "editor".into(),
            ..Default::default()
        };
        assert_eq!(
            machine
                .handle(&settings, &app, Copy, IntPoint::default(), time)
                .is_some(),
            expected
        );
    }
}
