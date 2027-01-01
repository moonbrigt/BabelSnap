use super::*;
use std::cell::Cell;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, RPC_E_DISCONNECTED};

const FRAME: SelectionTarget = SelectionTarget { window: 1, pid: 2 };
const HOVER: SelectionTriggerMode = SelectionTriggerMode::SelectionHoverIcon;
const DRAG: SelectionTriggerMode = SelectionTriggerMode::HoldModifierDrag;

#[test]
fn hover_click_and_modifier_drag_copy_browser_text_without_a_uia_owner() {
    // Diagnostics owns a process-wide sink. Run this path in isolation.
    const CHILD: &str = "BABELSNAP_SELECTION_FALLBACK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .env("BABELSNAP_DIAG_LOG", "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let session = crate::diagnostics::start(dir.path()).unwrap();
    for mode in [HOVER, DRAG] {
        let sample = SelectionSample {
            target: FRAME,
            point: Default::default(),
            input: SelectionInput::Up { held: true },
            time: Instant::now(),
            clipboard_sequence: 0,
            // Clicking the icon supersedes the drag press. No native focus
            // handle is required for a browser drag either.
            focus: (mode == HOVER).then(Default::default),
        };
        let sample = if mode == HOVER {
            sample.at_hover_click()
        } else {
            sample
        };
        let current = || {
            target_issue(sample.target, FRAME, false).is_none()
                && sample.focus_issue(mode).is_none()
        };
        let released = Cell::new(false);
        let reads = Cell::new(0);
        let result = acquire_with_fallback(
            SelectionSource::for_gesture(false),
            mode,
            &current,
            || {
                reads.set(reads.get() + 1);
                let (stage, error) = if mode == HOVER {
                    (Stage::UiaTextPattern, windows::core::Error::empty())
                } else {
                    (Stage::UiaSelection, E_ACCESSDENIED.into())
                };
                Err(error).inspect_err(uia_failure(stage))
            },
            || {
                assert!(!released.replace(true));
                Ok(true)
            },
            || {
                assert!(released.get());
                copy_from_window(
                    "chrome",
                    "chrome_widgetwin_1",
                    "",
                    clipboard::simulated_copy,
                )
            },
        )
        .unwrap();
        assert_eq!(result.as_deref(), Some("tweet"));
        assert_eq!(reads.get(), if mode == DRAG { 2 } else { 1 });
    }
    drop(session);
    let log = std::fs::read_to_string(crate::diagnostics::log_path(dir.path())).unwrap();
    for (stage, outcome) in [
        ("uia_selection", "unavailable"),
        ("clipboard_backup_retry", "sequence_changed"),
        ("clipboard_restore", "ok"),
        ("clipboard_copy", "acquired"),
    ] {
        assert_eq!(
            log.lines()
                .filter(|line| line.contains(&format!(" stage={stage} "))
                    && line.ends_with(&format!(" outcome={outcome}")))
                .count(),
            2,
            "{log}"
        );
    }
    assert!(
        log.lines()
            .any(|line| line.contains(" stage=UiaTextPattern ")
                && line.ends_with(" outcome=empty")
                && !line.contains("hresult="))
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.contains(" stage=UiaSelection ")
                && line.contains(" hresult=0x80070005")
                && line.ends_with(" outcome=fallback"))
            .count(),
        2
    );
    assert!(!log.contains("tweet") && !log.contains("newer") && !log.contains("unknown"));
}

#[test]
fn provider_errors_and_cold_empty_ranges_reach_desktop_copy() {
    for mode in [HOVER, DRAG] {
        for code in [
            Some(E_ACCESSDENIED),
            Some(RPC_E_DISCONNECTED),
            Some(E_FAIL),
            None,
        ] {
            let result = acquire_with_fallback(
                SelectionSource::UiaOrCopy,
                mode,
                &|| true,
                || match code {
                    Some(code) => Err(code.into()),
                    None => Ok(SelectionRead::Empty),
                },
                || Ok(true),
                || copy_from_window("reader", "custom", "edit", || Ok(Some("document".into()))),
            )
            .unwrap();
            assert_eq!(result.as_deref(), Some("document"));
        }
    }
}

#[test]
fn terminal_process_frame_or_child_never_receives_ctrl_c() {
    for (process, root, child) in [
        ("windowsterminal", "", ""),
        ("cmd", "", ""),
        ("powershell", "", ""),
        ("pwsh", "", ""),
        ("host", "cascadia_hosting_window_class", ""),
        ("host", "consolewindowclass", ""),
        ("host", "", "consolewindowclass"),
        ("mintty", "", ""),
    ] {
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            HOVER,
            &|| true,
            || Ok(SelectionRead::Unavailable),
            || Ok(true),
            || {
                copy_from_window(process, root, child, || {
                    panic!("injected Ctrl+C into a terminal")
                })
            },
        )
        .unwrap();
        assert_eq!(result, None);
    }
}

#[test]
fn own_windows_cancellation_and_foreground_switches_stop_acquisition() {
    let own = SelectionTarget {
        pid: std::process::id(),
        ..FRAME
    };
    assert_eq!(target_issue(own, own, false), Some("self_window"));
    assert_eq!(target_issue(FRAME, FRAME, true), Some("cancelled"));
    assert_eq!(
        target_issue(FRAME, SelectionTarget { window: 3, ..FRAME }, false),
        Some("foreground_changed")
    );
    for mode in [HOVER, DRAG] {
        let active = Cell::new(true);
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            mode,
            &|| active.get(),
            || Ok(SelectionRead::Unavailable),
            || {
                active.set(false);
                Ok(true)
            },
            || panic!("target changed while waiting"),
        )
        .unwrap();
        assert_eq!(result, None);
    }
}

#[test]
fn fresh_native_text_wins_and_native_only_never_copies() {
    for source in [SelectionSource::UiaOnly, SelectionSource::UiaOrCopy] {
        let released = Cell::new(false);
        let result = acquire_with_fallback(
            source,
            DRAG,
            &|| true,
            || {
                Ok(if released.get() {
                    SelectionRead::Text("fresh".into())
                } else {
                    SelectionRead::Unavailable
                })
            },
            || {
                released.set(true);
                Ok(true)
            },
            || panic!("already acquired"),
        )
        .unwrap();
        assert_eq!(result.as_deref(), Some("fresh"));
    }
    for mode in [HOVER, DRAG] {
        let result = acquire_with_fallback(
            SelectionSource::UiaOnly,
            mode,
            &|| true,
            || Ok(SelectionRead::Unavailable),
            || Ok(true),
            || panic!("native-only request touched clipboard"),
        )
        .unwrap();
        assert_eq!(result, None);
    }
}

#[test]
fn losing_the_foreground_before_get_text_does_not_read_or_copy() {
    let active = Cell::new(true);
    let selected = read_ranges(
        &|| active.get(),
        || Ok((1, ())),
        |_, _| Ok(()),
        |_| {
            active.set(false);
            Ok(-1)
        },
        |_| panic!("lost focus before checking ownership"),
        |_| panic!("lost focus before GetText"),
    )
    .unwrap();
    assert_eq!(selected, SelectionRead::Stale);
}

#[test]
fn losing_focus_during_confirmation_stops_before_the_next_provider_call() {
    for lose_during_element in [false, true] {
        let active = Cell::new(true);
        let current = || active.get();
        let confirmed = Cell::new(false);
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            HOVER,
            &current,
            || {
                let selected = read_ranges(
                    &current,
                    || Ok((1, confirmed.replace(true))),
                    |second, _| {
                        if *second && lose_during_element {
                            active.set(false);
                        }
                        Ok(*second)
                    },
                    |second| {
                        assert!(current(), "checked endpoints after losing focus");
                        if *second {
                            active.set(false);
                        }
                        Ok(-1)
                    },
                    |_| Ok(RangeOwner::Focus),
                    |second| {
                        assert!(!second, "read text again after losing focus");
                        Ok("tweet".into())
                    },
                )?;
                assert_eq!(selected, SelectionRead::Stale);
                Ok(selected)
            },
            || panic!("stale reads cannot retry"),
            || panic!("stale reads cannot copy"),
        )
        .unwrap();
        assert_eq!(result, None);
    }
}

#[test]
fn document_ranges_must_be_verified_before_both_text_reads() {
    for (first, second, expected, reads) in [
        (
            RangeOwner::Unverified,
            RangeOwner::Focus,
            SelectionRead::Unavailable,
            0,
        ),
        (
            RangeOwner::FocusLost,
            RangeOwner::Focus,
            SelectionRead::Stale,
            0,
        ),
        (
            RangeOwner::Focus,
            RangeOwner::FocusLost,
            SelectionRead::Stale,
            1,
        ),
        (
            RangeOwner::Focus,
            RangeOwner::Unverified,
            SelectionRead::RangeChanged,
            1,
        ),
        (
            RangeOwner::Focus,
            RangeOwner::Focus,
            SelectionRead::Text("sample".into()),
            2,
        ),
    ] {
        let confirmed = Cell::new(false);
        let count = Cell::new(0);
        let result = read_ranges(
            &|| true,
            || Ok((1, confirmed.replace(true))),
            |again, _| Ok(*again),
            |_| Ok(-1),
            |again| Ok(if *again { second } else { first }),
            |_| {
                count.set(count.get() + 1);
                Ok("sample".into())
            },
        )
        .unwrap();
        assert_eq!(result, expected);
        assert_eq!(count.get(), reads);
    }
}

#[test]
fn failed_ownership_query_allows_copy_without_reading_document_text() {
    let result = acquire_with_fallback(
        SelectionSource::UiaOrCopy,
        SelectionTriggerMode::SelectThenHotkey,
        &|| true,
        || {
            read_ranges(
                &|| true,
                || Ok((1, ())),
                |_, _| Ok(()),
                |_| Ok(-1),
                |_| Err(RPC_E_DISCONNECTED.into()),
                |_| panic!("unverified document text"),
            )
        },
        || Ok(true),
        || Ok(Some("copied".into())),
    )
    .unwrap();
    assert_eq!(result.as_deref(), Some("copied"));
}

#[test]
fn rebuilt_browser_ranges_with_the_same_text_are_accepted() {
    let confirmed = Cell::new(false);
    let result = acquire_with_fallback(
        SelectionSource::UiaOrCopy,
        HOVER,
        &|| true,
        || {
            read_ranges(
                &|| true,
                || Ok((1, confirmed.replace(true))),
                |second, _| Ok(*second),
                |_| Ok(-1),
                |_| Ok(RangeOwner::Focus),
                |_| Ok("tweet".into()),
            )
        },
        || panic!("confirmed text does not need another read"),
        || panic!("confirmed text must not touch the clipboard"),
    )
    .unwrap();
    assert_eq!(result.as_deref(), Some("tweet"));
}

#[test]
fn rebuilt_ranges_keep_original_indices_when_empty_ranges_precede_text() {
    for changed_empty in [false, true] {
        let confirmed = Cell::new(false);
        let selected = read_ranges(
            &|| true,
            || Ok((2, confirmed.replace(true))),
            |second, i| Ok((*second, i)),
            |(second, i)| {
                Ok(if *i == 0 && (!*second || !changed_empty) {
                    0
                } else {
                    -1
                })
            },
            |_| Ok(RangeOwner::Focus),
            |(_, i)| {
                assert_eq!(*i, 1, "a newly filled range must stop confirmation");
                Ok("tweet".into())
            },
        )
        .unwrap();
        assert_eq!(
            selected,
            if changed_empty {
                SelectionRead::RangeChanged
            } else {
                SelectionRead::Text("tweet".into())
            }
        );
    }
}

#[test]
fn changed_text_returned_after_the_deadline_still_blocks_copy() {
    let confirmed = Cell::new(false);
    let selected = read_ranges(
        &|| true,
        || Ok((1, confirmed.replace(true))),
        |second, _| Ok(*second),
        |_| Ok(-1),
        |_| Ok(RangeOwner::Focus),
        |second| {
            if *second {
                thread::sleep(UIA_RANGE_TIMEOUT);
                Ok("new".into())
            } else {
                Ok("old".into())
            }
        },
    )
    .unwrap();
    assert_eq!(selected, SelectionRead::RangeChanged);
}

#[test]
fn confirmed_range_changes_still_block_publication_and_copy() {
    for mode in [HOVER, DRAG] {
        for (new_count, new_text) in [(1, "new"), (2, "old"), (0, "old")] {
            let confirmed = Cell::new(false);
            let result = acquire_with_fallback(
                SelectionSource::UiaOrCopy,
                mode,
                &|| true,
                || {
                    let selected = read_ranges(
                        &|| true,
                        || {
                            let second = confirmed.replace(true);
                            Ok((if second { new_count } else { 1 }, second))
                        },
                        |second, _| Ok(*second),
                        |_| Ok(-1),
                        |_| Ok(RangeOwner::Focus),
                        |second| Ok(if *second { new_text } else { "old" }.into()),
                    )?;
                    assert_eq!(selected, SelectionRead::RangeChanged);
                    Ok(selected)
                },
                || panic!("a confirmed change cannot be retried"),
                || panic!("a confirmed change cannot copy"),
            )
            .unwrap();
            assert_eq!(result, None);
        }
    }
}
