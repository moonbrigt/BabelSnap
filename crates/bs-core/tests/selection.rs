use SelectionInput::*;
use SelectionTriggerMode::*;
use bs_core::{selection::*, *};

const DOWN: SelectionInput = Down { held: false };

fn event(
    machine: &mut SelectionTriggerStateMachine,
    settings: &SelectionSettings,
    input: SelectionInput,
    x: i32,
    t: u64,
    process: &str,
) -> Option<SelectionAction> {
    decision(machine, settings, input, x, t, process)
        .ok()
        .flatten()
}

fn decision(
    machine: &mut SelectionTriggerStateMachine,
    settings: &SelectionSettings,
    input: SelectionInput,
    x: i32,
    t: u64,
    process: &str,
) -> Result<Option<SelectionAction>, GestureMiss> {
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
            event(&mut m, &s, DOWN, x, t, "Editor");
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
    event(&mut m, &s, DOWN, 0, 0, "editor");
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
fn fast_hold_modifier_drag_keeps_modifier_pressed_at_mouse_down() {
    let s = SelectionSettings::default();
    for duration in [60, 80, 100] {
        let mut m = SelectionTriggerStateMachine::default();
        event(&mut m, &s, Down { held: true }, 0, 0, "editor");
        event(
            &mut m,
            &s,
            modifier(HoldModifier::Ctrl, false),
            7,
            duration - 5,
            "editor",
        );
        let action = event(&mut m, &s, Up { held: false }, 8, duration, "editor").unwrap();
        assert_eq!(action.position, IntPoint::new(8, 0));
    }
}

fn modifier(key: HoldModifier, pressed: bool) -> SelectionInput {
    Modifier { key, pressed }
}

#[test]
fn modifier_pressed_and_released_inside_drag_remains_part_of_that_drag() {
    for key in [HoldModifier::Ctrl, HoldModifier::Alt, HoldModifier::Shift] {
        let s = SelectionSettings {
            hold_modifier: key,
            ..Default::default()
        };
        let mut m = SelectionTriggerStateMachine::default();
        event(&mut m, &s, DOWN, 0, 0, "editor");
        event(&mut m, &s, modifier(key, true), 2, 10, "editor");
        event(&mut m, &s, modifier(key, false), 3, 20, "editor");
        assert!(event(&mut m, &s, Up { held: false }, 8, 500, "editor").is_some());
    }
}

#[test]
fn release_without_a_press_sample_is_limited_to_grace_inside_the_drag() {
    let s = SelectionSettings::default();
    for delay in [0, 120, 250, 251] {
        let mut m = SelectionTriggerStateMachine::default();
        event(&mut m, &s, DOWN, 0, 0, "editor");
        event(
            &mut m,
            &s,
            modifier(HoldModifier::Ctrl, false),
            7,
            10,
            "editor",
        );
        assert_eq!(
            event(&mut m, &s, Up { held: false }, 8, 10 + delay, "editor").is_some(),
            delay <= 250
        );
    }
}

#[test]
fn ordinary_clicks_drags_and_double_clicks_ignore_unrelated_modifier_releases() {
    let s = SelectionSettings::default();
    let mut m = SelectionTriggerStateMachine::default();
    for (time, end, expected) in [
        (0, 0, GestureMiss::ShortDrag),
        (90, 0, GestureMiss::Modifier),
        (180, 8, GestureMiss::Modifier),
    ] {
        assert_eq!(decision(&mut m, &s, DOWN, 0, time, "editor"), Ok(None));
        assert_eq!(
            decision(&mut m, &s, Up { held: false }, end, time + 60, "editor"),
            Err(expected)
        );
        for (offset, pressed) in [(65, true), (70, false)] {
            assert_eq!(
                decision(
                    &mut m,
                    &s,
                    modifier(HoldModifier::Ctrl, pressed),
                    end,
                    time + offset,
                    "editor"
                ),
                Ok(None)
            );
        }
    }
}

#[test]
fn gesture_miss_distinguishes_missing_start_short_drag_and_modifier() {
    let s = SelectionSettings::default();
    let mut m = SelectionTriggerStateMachine::default();
    let up = Up { held: false };
    assert_eq!(
        decision(&mut m, &s, up, 8, 0, "editor"),
        Err(GestureMiss::MissingStart)
    );
    event(&mut m, &s, Down { held: true }, 0, 1, "editor");
    assert_eq!(
        decision(&mut m, &s, up, 7, 64, "editor"),
        Err(GestureMiss::ShortDrag)
    );
    event(&mut m, &s, DOWN, 0, 65, "editor");
    assert_eq!(
        decision(&mut m, &s, up, 8, 128, "editor"),
        Err(GestureMiss::Modifier)
    );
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
    event(&mut m, &s, DOWN, 0, 0, "editor");
    event(
        &mut m,
        &s,
        modifier(HoldModifier::Ctrl, false),
        1,
        5,
        "editor",
    );
    assert!(event(&mut m, &s, Up { held: false }, 8, 6, "editor").is_none());
    assert!(
        event(
            &mut m,
            &s,
            modifier(HoldModifier::Alt, false),
            8,
            7,
            "editor"
        )
        .is_none()
    );
    assert!(
        event(
            &mut m,
            &s,
            modifier(HoldModifier::Shift, false),
            8,
            7,
            "other"
        )
        .is_none()
    );
    for (p, t) in [("first", 10), ("second", 11)] {
        event(&mut m, &s, DOWN, 0, t, p);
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
                .is_ok_and(|action| action.is_some()),
            expected
        );
    }
}
