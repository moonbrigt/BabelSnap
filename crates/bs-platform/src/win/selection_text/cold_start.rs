use super::*;
use std::cell::Cell;

const FRAME: SelectionTarget = SelectionTarget { window: 1, pid: 2 };

#[test]
fn custom_richedit_prefix_cannot_prove_native_password_safety() {
    for class in [
        "edit",
        "richedit",
        "richedit20a",
        "richedit20w",
        "richedit50w",
    ] {
        assert_eq!(native_password_from_char(class, 0), Some(false));
    }
    assert_eq!(native_password_from_char("richeditcustom", 0), None);
    assert_eq!(native_password_from_char("richeditcustom", 42), Some(true));
    assert_eq!(
        guarded_focus::<u32>(Err(FocusIssue::UiaFocusMissing), || {
            Ok(native_password_from_char("richeditcustom", 0))
        }),
        Err(FocusIssue::UiaPasswordUnknown)
    );
}

#[test]
fn empty_drag_never_copies_from_code_editors_terminals_or_unknown_surfaces() {
    let renderer = "chrome_renderwidgethosthwnd";
    for process in [
        "windowsterminal",
        "cmd",
        "powershell",
        "pwsh",
        "conhost",
        "mintty",
        "alacritty",
        "wezterm",
        "kitty",
        "code",
        "devenv",
        "idea64",
        "sublime_text",
        "custom-editor",
    ] {
        for class in [
            renderer,
            "cascadia_hosting_window_class",
            "consolewindowclass",
            "custom",
        ] {
            assert!(!browser_content_window(process, class));
        }
    }
    assert!(!browser_content_window("chrome", "custom"));
    assert!(!browser_content_window("chrome", "mozillawindowclass"));
    assert!(!browser_content_window("firefox", renderer));
}

#[test]
fn browser_inputs_need_explicit_read_only_and_writable_content_is_blocked() {
    for control in [UIA_EditControlTypeId, UIA_ComboBoxControlTypeId] {
        assert!(browser_content_control(control, Some(true), None, None));
        for value in [Some(false), None] {
            assert!(!browser_content_control(control, value, None, None));
        }
    }
    for control in [
        UIA_DocumentControlTypeId,
        UIA_GroupControlTypeId,
        UIA_CustomControlTypeId,
        UIA_PaneControlTypeId,
        UIA_EditControlTypeId,
        UIA_ComboBoxControlTypeId,
    ] {
        assert!(!browser_content_control(
            control,
            Some(false),
            Some(true),
            None
        ));
        assert!(!browser_content_control(
            control,
            Some(true),
            Some(false),
            None
        ));
        assert!(!browser_content_control(
            control,
            Some(true),
            Some(true),
            Some(false)
        ));
    }
}

#[test]
fn only_real_uia_reserved_attributes_are_accepted_as_unknown() -> windows::core::Result<()> {
    // UIA constants only. No desktop focus lookup, input injection or clipboard access.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _apartment = Apartment;
    let client = automation()?;
    let unsupported = VARIANT::from(unsafe { client.ReservedNotSupportedValue()? });
    let mixed = VARIANT::from(unsafe { client.ReservedMixedAttributeValue()? });
    for range in [false, true] {
        assert_eq!(read_only_attribute(&client, &unsupported, range)?, None);
        assert!(read_only_attribute(&client, &VARIANT::default(), range).is_err());
        for flag in [false, true] {
            assert_eq!(
                read_only_attribute(&client, &VARIANT::from(flag), range)?,
                Some(flag)
            );
        }
    }
    assert_eq!(read_only_attribute(&client, &mixed, true)?, None);
    assert!(read_only_attribute(&client, &mixed, false).is_err());
    Ok(())
}

#[test]
fn empty_drag_rechecks_virtual_focus_and_password_after_property_queries() {
    for (next, password, query_fails) in [
        (2, Some(true), false),
        (1, None, false),
        (2, Some(false), false),
        (1, Some(false), true),
    ] {
        let queried = Cell::new(false);
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            true,
            false,
            |_| Ok(SelectionRead::Empty),
            || Ok(true),
            |empty| {
                safe_selection(
                    empty,
                    || {
                        let current = if queried.get() {
                            (next, password)
                        } else {
                            (1, Some(false))
                        };
                        refresh_focus_after_release(
                            || Ok(()),
                            || None,
                            || Ok(Some(current)),
                            |owner| compare_focus(Some(&1), Some(owner), |a, b| Some(a == b)),
                            || false,
                        )
                        .map(Some)
                    },
                    |element| {
                        assert_eq!(*element, 1);
                        assert!(!queried.replace(true));
                        if query_fails {
                            return Err(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32).into());
                        }
                        Ok(browser_content_control(
                            UIA_DocumentControlTypeId,
                            None,
                            None,
                            None,
                        ))
                    },
                )
            },
            |_| panic!("stale or unverified browser reached clipboard::copy"),
        );
        assert!(queried.get());
        if password == Some(false) {
            assert_eq!(result.unwrap(), None);
        } else {
            assert!(matches!(result, Err(PlatformError::SelectionProtected)));
        }
    }
}

#[test]
fn empty_drag_checks_text_and_text_edit_on_non_input_controls() {
    for (control, text, text_edit, allowed) in [
        (UIA_GroupControlTypeId, Some(false), None, false),
        (UIA_CustomControlTypeId, Some(false), None, false),
        (UIA_PaneControlTypeId, Some(false), None, false),
        (UIA_GroupControlTypeId, None, Some(false), false),
        (UIA_DocumentControlTypeId, None, None, true),
        (UIA_TextControlTypeId, Some(true), None, true),
        (UIA_HyperlinkControlTypeId, None, None, true),
    ] {
        let probes = Cell::new(0);
        let result = safe_selection(
            true,
            || {
                probes.set(probes.get() + 1);
                Ok(Some(1))
            },
            |_| Ok(browser_content_control(control, None, text, text_edit)),
        )
        .unwrap();
        assert_eq!(result, allowed);
        assert_eq!(probes.get(), if allowed { 2 } else { 1 });
    }
}

#[test]
fn drag_rechecks_empty_policy_even_when_one_text_pattern_lookup_fails() {
    let renderer = "chrome_renderwidgethosthwnd";
    for (process, control, allowed) in [
        ("code", UIA_DocumentControlTypeId, false),
        ("windowsterminal", UIA_TextControlTypeId, false),
        ("chrome", UIA_EditControlTypeId, false),
        ("msedge", UIA_ComboBoxControlTypeId, false),
        ("chrome", UIA_DocumentControlTypeId, true),
        ("chrome", UIA_HyperlinkControlTypeId, true),
        ("msedge", UIA_GroupControlTypeId, true),
        ("msedge", UIA_TextControlTypeId, true),
    ] {
        for (first_empty, second_empty) in [(true, true), (true, false), (false, true)] {
            let reads = Cell::new(0);
            let result = acquire_with_fallback(
                SelectionSource::UiaOrCopy,
                true,
                false,
                |released| {
                    reads.set(reads.get() + 1);
                    let empty = if released { second_empty } else { first_empty };
                    Ok(if empty {
                        SelectionRead::Empty
                    } else {
                        SelectionRead::Unavailable
                    })
                },
                || Ok(true),
                |empty| {
                    assert!(empty);
                    Ok(browser_content_window(process, renderer)
                        && browser_content_control(control, None, None, None))
                },
                |check| {
                    assert!(allowed && check()?);
                    Ok(Some("drag".into()))
                },
            )
            .unwrap();
            assert_eq!(reads.get(), 2);
            assert_eq!(result.as_deref(), allowed.then_some("drag"));
        }
    }
}

#[test]
fn unavailable_text_pattern_still_requires_a_verified_non_password_focus() {
    for password in [Some(false), Some(true), None] {
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            true,
            false,
            |_| Ok(SelectionRead::Unavailable),
            || Ok(true),
            |empty| {
                assert!(!empty);
                let owner = focus_check(|| {
                    refresh_focus_after_release(
                        || Ok(()),
                        || None,
                        || Ok(Some((7, password))),
                        |_| Ok(()),
                        || false,
                    )
                })?;
                Ok(owner == Some(7))
            },
            |check| {
                assert_eq!(password, Some(false));
                assert!(check()?);
                Ok(Some("link".into()))
            },
        );
        if password == Some(false) {
            assert_eq!(result.unwrap().as_deref(), Some("link"));
        } else {
            assert!(matches!(result, Err(PlatformError::SelectionProtected)));
        }
    }
}

#[test]
fn mixed_browser_document_and_content_controls_allow_empty_drag_copy() {
    for control in [
        UIA_DocumentControlTypeId,
        UIA_TextControlTypeId,
        UIA_HyperlinkControlTypeId,
        UIA_GroupControlTypeId,
        UIA_PaneControlTypeId,
        UIA_ListControlTypeId,
        UIA_ListItemControlTypeId,
        UIA_TableControlTypeId,
        UIA_DataItemControlTypeId,
        UIA_CustomControlTypeId,
        UIA_ImageControlTypeId,
    ] {
        assert!(
            browser_content_control(control, None, None, None),
            "{control:?}"
        );
    }
    for process in [
        "chrome", "msedge", "chromium", "brave", "opera", "vivaldi", "firefox",
    ] {
        let classes: &[&str] = if process == "firefox" {
            &["mozillawindowclass"]
        } else {
            &["chrome_renderwidgethosthwnd", "intermediate d3d window"]
        };
        for class in classes {
            assert!(browser_content_window(process, class), "{process} {class}");
        }
    }
}

#[test]
fn browser_read_only_check_is_repeated_before_injection() {
    let writable = Cell::new(false);
    let result = acquire_with_fallback(
        SelectionSource::UiaOrCopy,
        true,
        false,
        |_| Ok(SelectionRead::Empty),
        || Ok(true),
        |empty| {
            assert!(empty);
            Ok(browser_content_control(
                UIA_DocumentControlTypeId,
                None,
                Some(!writable.get()),
                None,
            ))
        },
        |check| {
            writable.set(true);
            assert!(!check()?);
            Ok(None)
        },
    )
    .unwrap();
    assert!(writable.get());
    assert_eq!(result, None);
}

#[test]
fn access_denied_rpc_and_provider_failures_never_retry_or_copy() {
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, RPC_E_DISCONNECTED};
    for code in [E_ACCESSDENIED, RPC_E_DISCONNECTED, E_FAIL] {
        let calls = Cell::new(0);
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            true,
            false,
            |_| {
                let query = refresh_focus_after_release(
                    || Ok(()),
                    || Some(false),
                    || {
                        calls.set(calls.get() + 1);
                        focused_result::<(u32, Option<bool>)>(Err(
                            windows::core::Error::from_hresult(code),
                        ))
                    },
                    |_| panic!("hard failure has no owner"),
                    || panic!("hard failure must not retry"),
                );
                assert_eq!(query, Err(FocusIssue::UiaQueryFailed(code)));
                let checked =
                    focus_check(|| guarded_focus(query, || panic!("no native override")))?;
                assert!(checked.is_none());
                Ok(SelectionRead::Stale)
            },
            || panic!("do not wait after a hard failure"),
            |_| panic!("no copy checks after a hard failure"),
            |_| panic!("no copy after a hard failure"),
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(result, None);
    }
}

#[test]
fn unverified_browser_focus_cannot_authorize_copy() {
    for code in [
        S_OK,
        HRESULT(UIA_E_TIMEOUT as i32),
        HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32),
        HRESULT::from_win32(ERROR_TIMEOUT.0),
    ] {
        let calls = Cell::new(0);
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            true,
            false,
            |_| Ok(SelectionRead::Unavailable),
            || Ok(true),
            |_| {
                let query = refresh_focus_after_release(
                    || check_target(FRAME, &|| false, || FRAME, || true),
                    || None,
                    || {
                        calls.set(calls.get() + 1);
                        focused_result::<(u32, Option<bool>)>(Err(
                            windows::core::Error::from_hresult(code),
                        ))
                    },
                    |_| panic!("missing UIA owner"),
                    || true,
                );
                assert_eq!(query, Err(FocusIssue::UiaFocusMissing));
                Ok(focus_check(|| guarded_focus(query, || Ok(None)))?.is_some())
            },
            |_| panic!("stable browser HWND does not prove password safety"),
        );
        assert_eq!(calls.get(), 3);
        assert!(matches!(result, Err(PlatformError::SelectionProtected)));
    }
}

#[test]
fn first_drag_recovers_when_uia_becomes_ready_after_200_ms() {
    let elapsed = Cell::new(Duration::ZERO);
    let result = acquire_with_fallback(
        SelectionSource::UiaOrCopy,
        true,
        false,
        |_| {
            let owner = refresh_focus_after_release(
                || check_target(FRAME, &|| false, || FRAME, || true),
                || None,
                || {
                    if elapsed.get() < Duration::from_millis(200) {
                        focused_result(Err(windows::core::Error::from_hresult(HRESULT(
                            UIA_E_TIMEOUT as i32,
                        ))))
                    } else {
                        focused_result(Ok((7, Some(false))))
                    }
                },
                |owner| compare_focus(Some(&7), Some(owner), |a, b| Some(a == b)),
                || {
                    elapsed.set(elapsed.get() + FOCUS_RETRY_DELAY);
                    elapsed.get() < FOCUS_RETRY_WINDOW
                },
            );
            assert_eq!(owner, Ok(7));
            Ok(SelectionRead::Text("first drag".into()))
        },
        || panic!("UIA already supplied the text"),
        |_| Ok(true),
        |_| panic!("no copy required"),
    )
    .unwrap();
    assert_eq!(elapsed.get(), Duration::from_millis(200));
    assert_eq!(result.as_deref(), Some("first drag"));
}

#[test]
fn missing_uia_uses_guarded_copy_only_with_live_native_focus() {
    for (drag, native_matches, expected) in [(true, true, 1), (false, true, 1), (true, false, 0)] {
        let copies = Cell::new(0);
        let probe = || {
            let result = refresh_focus_after_release(
                || Ok(()),
                || Some(false),
                || Ok(None::<(u32, Option<bool>)>),
                |_| panic!("no UIA element to verify"),
                || false,
            );
            assert_eq!(result, Err(FocusIssue::UiaFocusMissing));
            focus_check(|| {
                guarded_focus(result, || {
                    check_target(FRAME, &|| false, || FRAME, || native_matches)?;
                    Ok(Some(false))
                })
            })
        };
        let text = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            drag,
            false,
            |_| {
                Ok(match probe()? {
                    Some(None) => SelectionRead::Unavailable,
                    None => SelectionRead::Stale,
                    Some(Some(_)) => panic!("cannot use an old element"),
                })
            },
            || Ok(true),
            |_| Ok(probe()?.is_some()),
            |_| {
                copies.set(copies.get() + 1);
                Ok(Some("fresh".into()))
            },
        )
        .unwrap();
        assert_eq!(copies.get(), expected);
        assert_eq!(text.as_deref(), (expected == 1).then_some("fresh"));
    }
}

#[test]
fn empty_browser_drag_retries_then_copies_but_edit_and_uia_only_do_not() {
    use SelectionSource::*;
    for (source, edit, reads, copies) in [
        (UiaOrCopy, false, 2, 1),
        (UiaOrCopy, true, 1, 0),
        (UiaOnly, false, 2, 0),
        (UiaOnly, true, 1, 0),
    ] {
        let count = Cell::new(0);
        let copied = Cell::new(0);
        let result = acquire_with_fallback(
            source,
            true,
            edit,
            |retry| {
                assert_eq!(retry, count.get() == 1);
                count.set(count.get() + 1);
                Ok(SelectionRead::Empty)
            },
            || Ok(true),
            |empty| {
                Ok(empty
                    && browser_content_control(UIA_DocumentControlTypeId, None, Some(true), None))
            },
            |_| {
                copied.set(copied.get() + 1);
                Ok(None)
            },
        )
        .unwrap();
        assert_eq!(result, None);
        assert_eq!((count.get(), copied.get()), (reads, copies));
    }
}

#[test]
fn release_recovery_prefers_fresh_text_and_never_copies_stale_ranges() {
    for stale in [false, true] {
        let text = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            true,
            false,
            |released| {
                Ok(if !released {
                    SelectionRead::Unavailable
                } else if stale {
                    SelectionRead::Stale
                } else {
                    SelectionRead::Text("ready".into())
                })
            },
            || Ok(true),
            |_| Ok(true),
            |_| panic!("no copy after a definitive read"),
        )
        .unwrap();
        assert_eq!(text.as_deref(), (!stale).then_some("ready"));
    }
}

#[test]
fn password_or_focus_change_at_copy_guard_never_reaches_clipboard() {
    let other = SelectionTarget { window: 2, ..FRAME };
    let probe = |uia, native| {
        refresh_focus_after_release(
            || Ok(()),
            || native,
            || Ok(uia),
            |element| compare_focus(Some(&1), Some(element), |a, b| Some(a == b)),
            || false,
        )
    };
    for (check, protected) in [
        (probe(Some((1, Some(true))), None), true),
        (probe(None, Some(true)), true),
        (probe(Some((1, Some(false))), Some(true)), true),
        (probe(Some((1, None)), None), true),
        (probe(Some((2, Some(false))), None), false),
        (Err(FocusIssue::UiaCompareError), false),
        (
            check_target(FRAME, &|| false, || other, || true).map(|_| 1),
            false,
        ),
        (
            check_target(FRAME, &|| false, || FRAME, || false).map(|_| 1),
            false,
        ),
        (
            check_target(FRAME, &|| true, || FRAME, || true).map(|_| 1),
            false,
        ),
    ] {
        let result = acquire_with_fallback(
            SelectionSource::UiaOrCopy,
            true,
            false,
            |_| Ok(SelectionRead::Empty),
            || Ok(true),
            |_| Ok(focus_check(|| guarded_focus(check, || Ok(Some(false))))?.is_some()),
            |_| panic!("unsafe clipboard access"),
        );
        if protected {
            assert!(matches!(result, Err(PlatformError::SelectionProtected)));
        } else {
            assert_eq!(result.unwrap(), None);
        }
    }
}

#[test]
fn missing_uia_after_binding_requires_the_original_non_password_owner() {
    for (password, focused, expected) in [
        (Some(false), Some(true), Ok(None)),
        (Some(false), Some(false), Err(FocusIssue::UiaElementChanged)),
        (Some(false), None, Err(FocusIssue::UiaFocusMissing)),
        (Some(true), Some(true), Err(FocusIssue::Protected)),
        (None, Some(true), Err(FocusIssue::UiaPasswordUnknown)),
    ] {
        let result = guarded_focus::<u32>(Err(FocusIssue::UiaFocusMissing), || {
            check_previous_owner(password, focused)?;
            Ok(password)
        });
        assert_eq!(result, expected);
    }
}
