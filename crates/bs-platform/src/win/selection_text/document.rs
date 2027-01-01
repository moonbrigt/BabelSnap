//! Some focusable browser containers leave TextPattern on the document.
//! Only inspect its selection when the focused control is a direct child.
use super::*;

// Compare UIA identities, not labels, coordinates or the selected text. The
// enclosing element covers the whole range, including both ends of a drag.
fn belongs_to_focus<E>(
    focus: &E,
    document: &E,
    enclosing: &E,
    parent: impl Fn(&E) -> windows::core::Result<E>,
    same: impl Fn(&E, &E) -> windows::core::Result<bool>,
) -> windows::core::Result<bool> {
    Ok(!same(document, enclosing)?
        && (same(focus, enclosing)? || same(focus, &parent(enclosing)?)?)
        && same(document, &parent(focus)?)?)
}

pub(super) fn read(
    client: &IUIAutomation2,
    focus: &IUIAutomationElement,
    current: &dyn Fn() -> bool,
) -> windows::core::Result<SelectionRead> {
    let pid = foreground_target().pid;
    unsafe {
        if pid == 0
            || focus.CurrentProcessId()? as u32 != pid
            || focus.CurrentControlType()? == UIA_DocumentControlTypeId
        {
            return Ok(SelectionRead::Unavailable);
        }
        let walker = client.ControlViewWalker()?;
        let document = walker.GetParentElement(focus)?;
        if document.CurrentProcessId()? as u32 != pid
            || document.CurrentControlType()? != UIA_DocumentControlTypeId
        {
            return Ok(SelectionRead::Unavailable);
        }
        let same = |a: &IUIAutomationElement, b: &IUIAutomationElement| {
            client.CompareElements(a, b).map(|v| v.as_bool())
        };
        let still_focused = || -> windows::core::Result<bool> {
            Ok(current() && same(focus, &client.GetFocusedElement()?)?)
        };
        if !still_focused()? {
            return Ok(SelectionRead::Stale);
        }
        let pattern =
            document.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)?;
        if !current() {
            return Ok(SelectionRead::Stale);
        }
        let result = read_pattern(&pattern, current, |range| {
            let enclosing = range.GetEnclosingElement()?;
            if enclosing.CurrentProcessId()? as u32 != pid
                || !belongs_to_focus(
                    focus,
                    &document,
                    &enclosing,
                    |el| walker.GetParentElement(el),
                    same,
                )?
            {
                return Ok(RangeOwner::Unverified);
            }
            Ok(if still_focused()? {
                RangeOwner::Focus
            } else {
                RangeOwner::FocusLost
            })
        })?;
        if matches!(result, SelectionRead::Stale | SelectionRead::RangeChanged) {
            return Ok(result);
        }
        if !still_focused()? {
            return Ok(SelectionRead::Stale);
        }
        // An empty document selection says nothing about the focused control.
        // Preserve the clipboard fallback that a missing TextPattern allowed.
        Ok(match result {
            SelectionRead::Empty => SelectionRead::Unavailable,
            selected => selected,
        })
    }
}

#[test]
fn document_selection_must_stay_inside_the_focused_container() {
    // Document 1 has two sibling containers (2 and 3), each with a text child.
    let same = |a: &u8, b: &u8| Ok(a == b);
    let parent = |id: &u8| Ok(*id / 2);
    for (enclosing, owned) in [(2, true), (4, true), (3, false), (6, false), (1, false)] {
        assert_eq!(
            belongs_to_focus(&2, &1, &enclosing, parent, same).unwrap(),
            owned
        );
    }
    assert!(!belongs_to_focus(&2, &7, &4, parent, same).unwrap());
    assert!(belongs_to_focus(&2, &1, &4, |_| Err(E_UNEXPECTED.into()), same).is_err());
}
