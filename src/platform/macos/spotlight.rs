//! Spotlight owns inline autocomplete; replace its bounded search query atomically.
use super::*;
use core_foundation::{
    array::CFArray,
    base::{CFType, TCFType},
    string::CFString,
};
use core_foundation_sys::base::CFRange;
use std::cell::Cell;

const AX_ERROR_NO_VALUE: i32 = -25212;
const AX_ERROR_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
const AX_ERROR_NOT_IMPLEMENTED: i32 = -25208;

pub(super) fn selected_range(focus: &Focus) -> Option<CFRange> {
    read_selected_range(focus).ok()
}

fn read_selected_range(focus: &Focus) -> Result<CFRange, i32> {
    decode_range(&read_ax_attribute(focus, "AXSelectedTextRange")?)
}

fn decode_range(value: &CFType) -> Result<CFRange, i32> {
    let mut range = CFRange {
        location: 0,
        length: 0,
    };
    unsafe {
        if core_foundation_sys::base::CFGetTypeID(value.as_CFTypeRef()) != AXValueGetTypeID()
            || AXValueGetValue(value.as_CFTypeRef(), 4, (&mut range as *mut CFRange).cast()) == 0
            || range.location < 0
            || range.length < 0
        {
            return Err(AX_ERROR_FAILURE);
        }
    }
    Ok(range)
}

// Accept rich editors' spacing and in-word English apostrophe substitutions.
// Keep delimiters, standalone quotation marks, and surrounding text exact.
fn matches_typed(actual: &[u16], typed: &[u16]) -> bool {
    actual.len() == typed.len()
        && actual.iter().zip(typed).enumerate().all(|(i, (&a, &t))| {
            a == t
                || (a == 0xa0 && t == 0x20)
                || (a == 0x2019
                    && t == 0x27
                    && i > 0
                    && i + 1 < typed.len()
                    && ascii_letter(typed[i - 1])
                    && ascii_letter(typed[i + 1]))
        })
}

fn ascii_letter(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|byte| byte.is_ascii_alphabetic())
}

fn suffix_range(value: &str, range: CFRange, expected: &str) -> Option<CFRange> {
    if range.length != 0 || value.len() > engine::MAX_SELECTION_BYTES {
        return None;
    }
    let units: Vec<_> = value.encode_utf16().collect();
    let suffix: Vec<_> = expected.encode_utf16().collect();
    let caret = usize::try_from(range.location).ok()?;
    let start = caret.checked_sub(suffix.len())?;
    if suffix.is_empty() || !matches_typed(units.get(start..caret)?, &suffix) {
        return None;
    }
    Some(CFRange {
        location: start as isize,
        length: suffix.len() as isize,
    })
}

#[test]
fn suffix_ranges_use_utf16_offsets_and_require_exact_text() {
    let caret = |location| CFRange {
        location,
        length: 0,
    };
    let range = suffix_range("🙂 receive שלום tail", caret(15), "receive שלום").unwrap();
    assert_eq!((range.location, range.length), (3, 12));
    for (location, expected) in [
        (2, "🙂"),
        (-1, "receive"),
        (100, "receive"),
        (15, "recieve שלום"),
        (15, ""),
    ] {
        if location == 2 {
            assert_eq!(
                suffix_range("🙂", caret(location), expected)
                    .unwrap()
                    .length,
                2
            );
        } else {
            assert!(suffix_range("🙂 receive שלום tail", caret(location), expected).is_none());
        }
    }
}

#[test]
fn suffix_edits_reject_stale_words_selections_and_unreadable_carets() {
    for (value, location, length, expected) in [
        ("previous receive ", 17, 0, "recieve "),
        ("previous keyboard ", 18, 0, "keyboad "),
        ("previous שלום ", 14, 0, "akuo "),
        ("previous akuo ", 14, 0, "שלום "),
        ("previous recieve next", 21, 0, "recieve "),
        ("previous recieve ", 17, 1, "recieve "),
        ("previous recieve ", 17, -1, "recieve "),
        ("previous recieve ", -1, 0, "recieve "),
        ("previous recieve ", 99, 0, "recieve "),
        ("previous recieve ", 17, 0, ""),
    ] {
        assert!(
            suffix_range(value, CFRange { location, length }, expected).is_none(),
            "must not erase {expected:?} from {value:?}"
        );
    }
    for expected in ["recieve ", "keyboad ", "akuo ", "שלום "] {
        let value = format!("previous 🙂 {expected}next");
        let location = format!("previous 🙂 {expected}").encode_utf16().count() as isize;
        let range = suffix_range(
            &value,
            CFRange {
                location,
                length: 0,
            },
            expected,
        )
        .unwrap();
        let mut units: Vec<_> = value.encode_utf16().collect();
        units.splice(
            range.location as usize..location as usize,
            "corrected ".encode_utf16(),
        );
        assert_eq!(
            String::from_utf16(&units).unwrap(),
            "previous 🙂 corrected next"
        );
    }
    assert!(suffix_range(
        &"x".repeat(engine::MAX_SELECTION_BYTES + 1),
        CFRange {
            location: 1,
            length: 0
        },
        "x"
    )
    .is_none());
}

fn same_range(a: CFRange, b: CFRange) -> bool {
    a.location == b.location && a.length == b.length
}

enum EditObservationError {
    Unavailable,
    TimedOut,
}

fn wait_for_edit(
    snapshot: &mut impl FnMut() -> Option<(String, CFRange)>,
    matches: impl Fn(&str, CFRange) -> bool,
) -> Result<(String, CFRange), EditObservationError> {
    let start = std::time::Instant::now();
    let timing = crate::timing::injection();
    loop {
        let (current, selection) = snapshot().ok_or(EditObservationError::Unavailable)?;
        if matches(&current, selection) {
            return Ok((current, selection));
        }
        if !crate::timing::pause_for_poll(start, timing.held_release_timeout, timing.held_poll) {
            return Err(EditObservationError::TimedOut);
        }
    }
}

fn confirm_edit(
    snapshot: &mut impl FnMut() -> Option<(String, CFRange)>,
    value: &str,
    range: Option<CFRange>,
) -> Option<()> {
    wait_for_edit(snapshot, |current, selection| {
        current == value && range.is_none_or(|range| same_range(selection, range))
    })
    .ok()
    .map(|_| ())
}

// Keep the source and coordinate system fixed for the entire transaction.
// Large documents and editors without AXValue only need to expose the tracked
// suffix. Their selection and caret are still absolute UTF-16 offsets.
#[derive(Clone, Copy)]
enum TextSource {
    Document,
    Suffix { start: isize, limit: isize },
}

impl TextSource {
    fn suffix(caret: CFRange, expected: &str, replacement: &str) -> Option<Self> {
        if caret.length != 0
            || expected.is_empty()
            || expected.len().max(replacement.len()) > engine::MAX_SELECTION_BYTES
        {
            return None;
        }
        let before = expected.encode_utf16().count() as isize;
        let start = caret.location.checked_sub(before)?;
        let limit = before.max(replacement.encode_utf16().count() as isize);
        start.checked_add(limit)?;
        (start >= 0).then_some(Self::Suffix { start, limit })
    }

    fn absolute(self, mut range: CFRange) -> Option<CFRange> {
        if let Self::Suffix { start, limit } = self {
            if range.location < 0
                || range.length < 0
                || range.location.checked_add(range.length)? > limit
            {
                return None;
            }
            range.location += start;
        }
        Some(range)
    }

    fn read_suffix(
        self,
        mut selection: CFRange,
        read: impl FnOnce(CFRange) -> Result<CFString, i32>,
    ) -> Result<(String, CFRange), i32> {
        let Self::Suffix { start, limit } = self else {
            return Err(AX_ERROR_FAILURE);
        };
        if selection.location < start || selection.length < 0 {
            return Err(AX_ERROR_FAILURE);
        }
        selection.location -= start;
        let length = selection
            .location
            .checked_add(selection.length)
            .filter(|&n| n <= limit)
            .ok_or(AX_ERROR_FAILURE)?;
        let text = read(CFRange {
            location: start,
            length,
        })?;
        if text.char_len() != length {
            return Err(AX_ERROR_FAILURE);
        }
        Ok((text.to_string(), selection))
    }
}

fn range_text(focus: &Focus, range: CFRange) -> Result<CFString, i32> {
    unsafe {
        let parameter = AXValueCreate(4, (&range as *const CFRange).cast());
        if parameter.is_null() {
            return Err(AX_ERROR_FAILURE);
        }
        let parameter = core_foundation::base::CFType::wrap_under_create_rule(parameter);
        let mut value = std::ptr::null();
        let status = AXUIElementCopyParameterizedAttributeValue(
            focus.0,
            CFString::new("AXStringForRange")
                .as_concrete_TypeRef()
                .cast(),
            parameter.as_CFTypeRef(),
            &mut value,
        );
        if status != 0 {
            return Err(status);
        }
        if value.is_null() {
            return Err(AX_ERROR_FAILURE);
        }
        core_foundation::base::CFType::wrap_under_create_rule(value)
            .downcast::<CFString>()
            .ok_or(AX_ERROR_FAILURE)
    }
}

extern "C" {
    fn AXUIElementCopyMultipleAttributeValues(
        element: *const c_void,
        attributes: core_foundation_sys::array::CFArrayRef,
        options: u32,
        values: *mut core_foundation_sys::array::CFArrayRef,
    ) -> i32;
}

// Ask the editor for both halves in one message. This reduces the window
// where a pending keystroke can appear in only one half of a snapshot.
// Still verify selection, text and focus at every existing edit boundary.
fn document_snapshot(focus: &Focus) -> Result<(Option<String>, CFRange), i32> {
    let names = CFArray::from_CFTypes(&[
        CFString::new("AXValue"),
        CFString::new("AXSelectedTextRange"),
    ]);
    let mut values = std::ptr::null();
    const STOP_ON_ERROR: u32 = 1;
    let status = unsafe {
        AXUIElementSetMessagingTimeout(focus.0, 0.05);
        AXUIElementCopyMultipleAttributeValues(
            focus.0,
            names.as_concrete_TypeRef(),
            STOP_ON_ERROR,
            &mut values,
        )
    };
    match status {
        0 if !values.is_null() => {
            let values = unsafe { CFArray::<CFType>::wrap_under_create_rule(values) };
            decode_snapshot(&values)
        }
        // Older controls and range-only editors may lack a bulk reader or AXValue.
        AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NO_VALUE | AX_ERROR_NOT_IMPLEMENTED => {
            Ok((document_value(focus)?, read_selected_range(focus)?))
        }
        0 => Err(AX_ERROR_FAILURE),
        error => Err(error),
    }
}

fn decode_snapshot(values: &CFArray<CFType>) -> Result<(Option<String>, CFRange), i32> {
    if values.len() != 2 {
        return Err(AX_ERROR_FAILURE);
    }
    let text = values
        .get(0)
        .and_then(|item| item.downcast::<CFString>())
        .ok_or(AX_ERROR_FAILURE)?;
    let selection = values.get(1).ok_or(AX_ERROR_FAILURE)?;
    let range = decode_range(&selection)?;
    Ok((bounded_document(text), range))
}

fn document_value(focus: &Focus) -> Result<Option<String>, i32> {
    let value = match read_ax_attribute(focus, "AXValue") {
        Ok(value) => value.downcast::<CFString>().ok_or(AX_ERROR_FAILURE)?,
        Err(AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NO_VALUE | AX_ERROR_NOT_IMPLEMENTED) => {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    Ok(bounded_document(value))
}

fn bounded_document(value: CFString) -> Option<String> {
    if value.char_len() > engine::MAX_SELECTION_BYTES as isize {
        return None;
    }
    let value = value.to_string();
    (value.len() <= engine::MAX_SELECTION_BYTES).then_some(value)
}

fn text_snapshot(
    engine: &Engine<Mac>,
    focus: &Focus,
    generation: u64,
    source: &Cell<Option<TextSource>>,
    edit: Option<(&str, &str)>,
) -> Option<(String, CFRange)> {
    retry_text_snapshot(|| {
        if !engine.replacement_valid_for(generation, focus) {
            return Err(AX_ERROR_FAILURE);
        }
        if let Some(window @ TextSource::Suffix { .. }) = source.get() {
            return window.read_suffix(read_selected_range(focus)?, |range| {
                range_text(focus, range)
            });
        }
        let (value, selection) = document_snapshot(focus)?;
        if let Some(value) = value.filter(|value| !value.is_empty() || selection.location == 0) {
            source.set(Some(TextSource::Document));
            return Ok((value, selection));
        }
        // Never change sources after reading a document or after a failed write.
        if source.get().is_some() {
            return Err(AX_ERROR_FAILURE);
        }
        let (expected, replacement) = edit.ok_or(AX_ERROR_FAILURE)?;
        let window =
            TextSource::suffix(selection, expected, replacement).ok_or(AX_ERROR_FAILURE)?;
        let snapshot = window.read_suffix(selection, |range| range_text(focus, range))?;
        // A partial match in a window provides no surrounding context for retry.
        suffix_range(&snapshot.0, snapshot.1, expected).ok_or(AX_ERROR_FAILURE)?;
        source.set(Some(window));
        Ok(snapshot)
    })
}

fn retry_text_snapshot(
    mut read: impl FnMut() -> Result<(String, CFRange), i32>,
) -> Option<(String, CFRange)> {
    match read() {
        // A busy editor can time out between publishing text and its selection.
        // Recheck focus and read both again. A setter may already have applied.
        Err(AX_ERROR_CANNOT_COMPLETE) => {
            let timing = crate::timing::injection();
            crate::timing::pause(timing.held_poll.min(timing.held_release_timeout));
            read().ok()
        }
        result => result.ok(),
    }
}

// Walk only through confirmed selections anchored at the original caret.
fn select_with_arrows(
    value: &str,
    caret: CFRange,
    target: CFRange,
    prefer_right: bool,
    mut snapshot: impl FnMut() -> Option<(String, CFRange)>,
    mut arrow: impl FnMut(bool, bool) -> Option<()>,
) -> Option<bool> {
    let limit = crate::timing::injection().held_release_timeout;
    for right in [prefer_right, !prefer_right] {
        let started = std::time::Instant::now();
        let mut current = caret;
        loop {
            let observed = if started.elapsed() < limit && arrow(right, true).is_some() {
                wait_for_edit(&mut snapshot, |text, range| {
                    text != value || !same_range(range, current)
                })
            } else {
                Err(EditObservationError::Unavailable)
            };
            let Ok((text, next)) = observed else {
                if (current.length != 0 || matches!(observed, Err(EditObservationError::TimedOut)))
                    && snapshot()
                        .is_some_and(|(text, range)| text == value && same_range(range, current))
                {
                    // Retry the opposite direction only after the submitted
                    // arrow's full observation period showed no movement.
                    if current.length == 0 {
                        break;
                    }
                    arrow(!right, false)?;
                    confirm_edit(&mut snapshot, value, Some(caret))?;
                }
                return None;
            };
            if text != value {
                return None;
            }
            if same_range(next, target) {
                return Some(right);
            }
            let end = next.location.checked_add(next.length)?;
            if end == caret.location
                && next.location >= target.location
                && next.location < current.location
            {
                current = next;
                continue;
            }
            // Visual arrow direction can be reversed in right-to-left text.
            // Collapse at the original anchor before trying the other direction.
            arrow(!right, false)?;
            confirm_edit(&mut snapshot, value, Some(caret))?;
            if next.location != caret.location || next.length == 0 {
                return None;
            }
            break;
        }
    }
    None
}

/// Equal edges are measured in Unicode scalars, then converted to AX offsets.
struct SuffixChange<'a> {
    leading: &'a str,
    inserted: &'a str,
    trailing: &'a str,
}

impl<'a> SuffixChange<'a> {
    fn between(expected: &str, replacement: &'a str) -> Self {
        let mut start = expected
            .chars()
            .zip(replacement.chars())
            .take_while(|(a, b)| a == b)
            .map(|(ch, _)| ch.len_utf8())
            .sum::<usize>();
        let suffix = expected[start..]
            .chars()
            .rev()
            .zip(replacement[start..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(ch, _)| ch.len_utf8())
            .sum::<usize>();
        let mut end = replacement.len() - suffix;
        // Literal keyboard insertion cannot emit an empty replacement. Keep one
        // adjacent scalar for deletions so composers never need a Delete event.
        if start == end && !replacement.is_empty() {
            if let Some(ch) = replacement[end..].chars().next() {
                end += ch.len_utf8();
            } else if let Some(ch) = replacement[..start].chars().next_back() {
                start -= ch.len_utf8();
            }
        }
        Self {
            leading: &replacement[..start],
            inserted: &replacement[start..end],
            trailing: &replacement[end..],
        }
    }

    fn range(&self, full: CFRange) -> CFRange {
        let leading = self.leading.encode_utf16().count() as isize;
        CFRange {
            location: full.location + leading,
            length: full.length - leading - self.trailing.encode_utf16().count() as isize,
        }
    }
}

// Keep the edit protocol shared with fault-injection tests, including readback.
fn replace_suffix(
    expected: &str,
    replacement: &str,
    mut snapshot: impl FnMut() -> Option<(String, CFRange)>,
    mut select: impl FnMut(CFRange, CFRange) -> Option<CFRange>,
    write: impl FnOnce(&str, CFRange, &str) -> Option<()>,
) -> Option<()> {
    let (mut original, mut caret) = snapshot()?;
    // Capture can be a few keystrokes ahead of a busy editor. Wait only when
    // a matching prefix anchors the edit. Even the final letter may still be
    // queued. Require the entire suffix and unchanged surroundings before selecting.
    let full = if let Some(range) = suffix_range(&original, caret, expected) {
        range
    } else {
        let (word, _) = expected.split_once(' ')?;
        if word.is_empty() || caret.length != 0 || original.len() > engine::MAX_SELECTION_BYTES {
            return None;
        }
        let before: Vec<_> = original.encode_utf16().collect();
        let typed: Vec<_> = expected.encode_utf16().collect();
        // Text and caret are separate AX reads. Either one can include the
        // pending Space first, especially with a remote browser renderer.
        let reported = usize::try_from(caret.location).ok()?;
        let pos = reported.min(before.len());
        let left = &before[..pos];
        let word_len = word.encode_utf16().count();
        // Keep short words exact. Longer words can be up to two UTF-16 units
        // behind, with at least three units already on screen.
        let min_seen = word_len.saturating_sub(2).max(3).min(word_len);
        let seen = (min_seen..typed.len())
            .rev()
            .find(|&n| n <= pos && matches_typed(&left[pos - n..], &typed[..n]))?;
        let start = pos - seen;
        let end = start + typed.len();
        if reported > end {
            return None;
        }
        let text_ahead = before
            .get(start..end)
            .is_some_and(|body| matches_typed(body, &typed));
        (original, caret) = wait_for_edit(&mut snapshot, |value, range| {
            if range.length != 0 || usize::try_from(range.location) != Ok(end) {
                return false;
            }
            let current: Vec<_> = value.encode_utf16().collect();
            current.get(..start) == Some(&before[..start])
                && (current.get(end..) == Some(&before[pos..])
                    || (text_ahead && current.get(end..) == before.get(end..)))
                && current
                    .get(start..end)
                    .is_some_and(|body| matches_typed(body, &typed))
        })
        .ok()?;
        suffix_range(&original, caret, expected)?
    };
    if expected == replacement {
        return Some(());
    }
    let change = SuffixChange::between(expected, replacement);
    let preferred = change.range(full);
    let collapsed = CFRange {
        location: full.location + replacement.encode_utf16().count() as isize,
        length: 0,
    };
    // Reject oversized writes before changing the selection, including rich-text
    // spaces and apostrophes retained on either side of a narrow edit.
    let wanted_text = |range: CFRange, inserted: &str| {
        let mut units: Vec<_> = original.encode_utf16().collect();
        units.splice(
            range.location as usize..(range.location + range.length) as usize,
            inserted.encode_utf16(),
        );
        let wanted = String::from_utf16(&units).ok()?;
        (wanted.len() <= engine::MAX_SELECTION_BYTES).then_some((wanted, units))
    };
    let narrow = wanted_text(preferred, change.inserted)?;
    let mut requested = None;
    let result = (|| {
        let (current, range) = snapshot()?;
        if current != original || !same_range(range, caret) {
            return None;
        }
        requested = Some(preferred);
        let selected = select(preferred, full)?;
        let (inserted, (wanted, units)) = if same_range(selected, preferred) {
            (change.inserted, narrow)
        } else if same_range(selected, full) {
            (replacement, wanted_text(full, replacement)?)
        } else {
            return None;
        };
        requested = Some(selected);
        confirm_edit(&mut snapshot, &original, Some(selected))?;
        write(&original, selected, inserted)?;
        // Confirm the text that actually reached the editor before moving the caret.
        let (applied, after) = wait_for_edit(&mut snapshot, |text, _| {
            if text == wanted {
                return true;
            }
            let actual: Vec<_> = text.encode_utf16().collect();
            let start = selected.location as usize;
            let end = start + inserted.encode_utf16().count();
            actual.len() == units.len()
                && actual[..start] == units[..start]
                && matches_typed(
                    &actual[full.location as usize..collapsed.location as usize],
                    &units[full.location as usize..collapsed.location as usize],
                )
                && actual[end..] == units[end..]
        })
        .ok()?;
        if same_range(after, collapsed) {
            return Some(());
        }
        select(collapsed, collapsed)?;
        confirm_edit(&mut snapshot, &applied, Some(collapsed))
    })();
    if let Some(selected) = requested.filter(|range| result.is_none() && !same_range(*range, caret))
    {
        // Restore only an unchanged document and our own temporary selection.
        if snapshot().is_some_and(|(value, range)| value == original && same_range(range, selected))
        {
            let _ = select(caret, caret);
        }
    }
    result
}

// A messaging timeout leaves the setter's outcome uncertain. Keep waiting for
// exact readback as with success, without issuing another write.
fn ax_write_may_have_applied(status: i32) -> Option<()> {
    matches!(status, 0 | AX_ERROR_CANNOT_COMPLETE).then_some(())
}

// An editor can advertise a writable range but explicitly refuse to set it.
fn select_range(
    native: &mut bool,
    set_range: impl FnOnce() -> Option<i32>,
    select_with_keys: impl FnOnce() -> Option<()>,
) -> Option<()> {
    if *native {
        match set_range()? {
            AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NOT_IMPLEMENTED => *native = false,
            status => return ax_write_may_have_applied(status),
        }
    }
    select_with_keys()
}

fn post_key_pairs<T>(
    events: &[T],
    mut valid: impl FnMut() -> bool,
    mut post: impl FnMut(&[T]),
) -> Option<()> {
    for pair in events.as_chunks::<2>().0 {
        if !valid() {
            return None;
        }
        post(pair);
    }
    Some(())
}

// DOM-backed fields can expose a writable AX value while the page keeps a
// separate draft in an input event handler. Inspect metadata, never DOM values.
fn exposes_dom_attributes(focus: &Focus) -> bool {
    ax_attribute_names(focus).is_some_and(|names| {
        names.iter().any(|name| {
            matches!(
                name.to_string().as_str(),
                "AXDOMIdentifier" | "AXDOMClassList"
            )
        })
    })
}

/// Confirm the exact selection before writing through accessibility or keyboard input.
pub(super) fn replace_expected_suffix(
    engine: &Engine<Mac>,
    focus: &Focus,
    expected: &str,
    replacement: &str,
    generation: u64,
    stage: &Cell<&'static str>,
) -> Option<()> {
    let text_attribute = CFString::new("AXSelectedText");
    let range_attribute = CFString::new("AXSelectedTextRange");
    let settable = |attribute: &CFString| unsafe {
        let mut writable = 0;
        AXUIElementIsAttributeSettable(focus.0, attribute.as_concrete_TypeRef(), &mut writable) == 0
            && writable != 0
    };
    let mut native_range = settable(&range_attribute);
    // These composers maintain draft state through keyboard input. An AX text
    // assignment can update the visible field without updating the draft.
    let composer_keys = !replacement.is_empty()
        && (matches!(
            Mac::app_id(focus).as_deref(),
            Some(
                T3_BUNDLE_ID
                    | "net.whatsapp.WhatsApp"
                    | "app.zen-browser.zen"
                    | "org.mozilla.firefox"
            )
        ) || exposes_dom_attributes(focus));
    let native_text = !composer_keys && native_range && settable(&text_attribute);
    if replacement.is_empty() && !native_text {
        return None;
    }
    let change = SuffixChange::between(expected, replacement);
    let planned_text = if native_range {
        change.inserted
    } else {
        replacement
    };
    let prepared = if native_text {
        Vec::new()
    } else {
        text_events(planned_text, composer_keys)?
    };
    let source = Cell::new(None);
    stage.set("could not read editor text and caret");
    let snapshot = || {
        let initial = source.get().is_none();
        let value = text_snapshot(
            engine,
            focus,
            generation,
            &source,
            Some((expected, replacement)),
        )?;
        if initial {
            stage.set("typed text or caret did not match");
        }
        Some(value)
    };
    let arrow = |right, shift| {
        if !engine.replacement_valid_for(generation, focus) {
            return None;
        }
        let code = if right { 124 } else { 123 };
        let down = DeferredEvent {
            kind: KCG_EVENT_KEY_DOWN,
            event: keyboard_event(code, true, shift)?,
        };
        let up = DeferredEvent {
            kind: KCG_EVENT_KEY_UP,
            event: keyboard_event(code, false, shift)?,
        };
        engine.injector.store(true, Ordering::Relaxed);
        post_events(&[down, up]);
        Some(())
    };
    let mut selection_direction = None;
    let set_native_range = |range: CFRange| {
        let range = source.get()?.absolute(range)?;
        if !engine.replacement_valid_for(generation, focus) {
            return None;
        }
        unsafe {
            let value = AXValueCreate(4, (&range as *const CFRange).cast());
            if value.is_null() {
                return None;
            }
            let value = core_foundation::base::CFType::wrap_under_create_rule(value);
            engine.injector.store(true, Ordering::Relaxed);
            Some(AXUIElementSetAttributeValue(
                focus.0,
                range_attribute.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
            ))
        }
    };
    let mut select_with_keys = |range: CFRange| {
        let (value, caret) = snapshot()?;
        if range.length == 0 {
            if caret.length == 0 || caret.location.checked_add(caret.length)? != range.location {
                return None;
            }
            return arrow(!selection_direction.take()?, false);
        }
        if !same_range(suffix_range(&value, caret, expected)?, range) {
            return None;
        }
        // A Hebrew run typically ends at its visual left edge.
        let prefer_right = expected
            .chars()
            .rev()
            .find(|ch| ch.is_alphabetic())
            .is_some_and(|ch| ('א'..='ת').contains(&ch));
        selection_direction = Some(select_with_arrows(
            &value,
            caret,
            range,
            prefer_right,
            snapshot,
            arrow,
        )?);
        Some(())
    };
    replace_suffix(
        expected,
        replacement,
        snapshot,
        |preferred, full| {
            stage.set("could not confirm editor selection or caret");
            // The bounded reader observes through the selection end. Keep
            // that end at the tracked caret until the replacement lands.
            let preferred = match source.get()? {
                TextSource::Document => preferred,
                TextSource::Suffix { .. } => full,
            };
            select_range(
                &mut native_range,
                || set_native_range(preferred),
                || select_with_keys(full),
            )?;
            Some(if native_range { preferred } else { full })
        },
        |original, range, inserted| {
            // Some controls expose only a value and selection range. Use selected
            // text as an additional check when the control supplies it.
            if let Some(selected) = ax_attribute(focus, "AXSelectedText") {
                let selected = selected.downcast::<CFString>()?;
                let units: Vec<_> = original.encode_utf16().collect();
                if selected.char_len() != range.length
                    || !matches_typed(
                        &selected.to_string().encode_utf16().collect::<Vec<_>>(),
                        &units[range.location as usize..(range.location + range.length) as usize],
                    )
                {
                    return None;
                }
            }
            let (value, selection) = snapshot()?;
            if value != original
                || !same_range(selection, range)
                || !engine.replacement_valid_for(generation, focus)
            {
                return None;
            }
            stage.set("editor did not confirm replacement");
            if native_text {
                let replacement_value = CFString::new(inserted);
                let status = unsafe {
                    AXUIElementSetAttributeValue(
                        focus.0,
                        text_attribute.as_concrete_TypeRef(),
                        replacement_value.as_CFTypeRef(),
                    )
                };
                if inserted.is_empty()
                    || !matches!(
                        status,
                        AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NOT_IMPLEMENTED
                    )
                {
                    return ax_write_may_have_applied(status);
                }
            }
            let events = if !native_text && inserted == planned_text {
                prepared
            } else {
                // A native setter explicitly refused. Prepare the literal fallback
                // for the range actually selected, then revalidate before posting.
                let fallback = text_events(inserted, composer_keys)?;
                let (value, selection) = snapshot()?;
                if value != original || !same_range(selection, range) {
                    return None;
                }
                fallback
            };
            post_key_pairs(
                &events,
                || engine.replacement_valid_for(generation, focus),
                post_events,
            )
        },
    )
}

// Accept only a caret at the query's end, or a selected inline-completion suffix.
// Match the exact engine-owned suffix before writing, preserving earlier query text.
fn query_replacement(
    value: &str,
    range: CFRange,
    expected: &str,
    replacement: &str,
) -> Option<String> {
    if value.len() > engine::MAX_SELECTION_BYTES || range.location < 0 || range.length < 0 {
        return None;
    }
    let units: Vec<u16> = value.encode_utf16().collect();
    let end = usize::try_from(range.location).ok()?;
    if end.checked_add(usize::try_from(range.length).ok()?)? != units.len() {
        return None;
    }
    let prefix = String::from_utf16(units.get(..end)?).ok()?;
    let untouched = prefix.strip_suffix(expected)?;
    Some(format!("{untouched}{replacement}"))
}

fn confirm_spotlight_query(
    query: &str,
    mut snapshot: impl FnMut() -> Option<(String, CFRange)>,
    move_caret: impl FnOnce() -> Option<()>,
) -> Option<()> {
    let matches = |value: &str, range| {
        query_replacement(value, range, query, query).as_deref() == Some(query)
    };
    let (value, range) = wait_for_edit(&mut snapshot, |value, range| {
        value == query || matches(value, range)
    })
    .ok()?;
    if matches(&value, range) {
        return Some(());
    }
    let (current, selection) = snapshot()?;
    if matches(&current, selection) {
        // Spotlight may have selected an autocomplete suffix in the meantime.
        return Some(());
    }
    if current != query || !same_range(range, selection) {
        return None;
    }
    move_caret()?;
    wait_for_edit(&mut snapshot, matches).ok().map(|_| ())
}

pub(super) fn replace_spotlight_query(
    engine: &Engine<Mac>,
    focus: &Focus,
    expected: &str,
    replacement: &str,
    generation: u64,
) -> Option<()> {
    let value_attribute = CFString::new("AXValue");
    let range_attribute = CFString::new("AXSelectedTextRange");
    unsafe {
        // Never fall back to blind Backspaces in Spotlight.
        for attribute in [&value_attribute, &range_attribute] {
            let mut writable = 0;
            if AXUIElementIsAttributeSettable(
                focus.0,
                attribute.as_concrete_TypeRef(),
                &mut writable,
            ) != 0
                || writable == 0
            {
                return None;
            }
        }
        let original_value = ax_attribute(focus, "AXValue")?.downcast::<CFString>()?;
        if original_value.char_len() > engine::MAX_SELECTION_BYTES as isize {
            return None;
        }
        let value = original_value.to_string();
        let range = selected_range(focus)?;
        let query = query_replacement(&value, range, expected, replacement)?;
        let replacement = CFString::new(&query);
        let caret = CFRange {
            location: query.encode_utf16().count() as isize,
            length: 0,
        };
        let caret_value = AXValueCreate(4, (&caret as *const CFRange).cast());
        if caret_value.is_null() {
            return None;
        }
        let caret_value = core_foundation::base::CFType::wrap_under_create_rule(caret_value);
        if !engine.replacement_valid_for(generation, focus)
            || selected_range(focus).is_none_or(|current| {
                current.location != range.location || current.length != range.length
            })
            || ax_attribute(focus, "AXValue")?.downcast::<CFString>()? != original_value
        {
            return None;
        }
        engine.injector.store(true, Ordering::Relaxed);
        ax_write_may_have_applied(AXUIElementSetAttributeValue(
            focus.0,
            value_attribute.as_concrete_TypeRef(),
            replacement.as_CFTypeRef(),
        ))?;
        confirm_spotlight_query(
            &query,
            || {
                text_snapshot(
                    engine,
                    focus,
                    generation,
                    &Cell::new(Some(TextSource::Document)),
                    None,
                )
            },
            || {
                if !engine.replacement_valid_for(generation, focus) {
                    return None;
                }
                ax_write_may_have_applied(AXUIElementSetAttributeValue(
                    focus.0,
                    range_attribute.as_concrete_TypeRef(),
                    caret_value.as_CFTypeRef(),
                ))
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn spotlight_waits_for_a_delayed_query_and_keeps_its_inline_completion() {
        let snapshots = Cell::new(0);
        assert_eq!(
            confirm_spotlight_query(
                "through",
                || {
                    let read = snapshots.get();
                    snapshots.set(read + 1);
                    let (value, location, length) = if read < 2 {
                        ("thermal", 4, 3)
                    } else if read == 2 {
                        ("through", 4, 3)
                    } else {
                        ("throughout", 7, 3)
                    };
                    Some((value.to_owned(), CFRange { location, length }))
                },
                || panic!("must preserve the selected completion suffix"),
            ),
            Some(())
        );
        assert_eq!(snapshots.get(), 4);
    }

    #[test]
    fn spotlight_moves_the_caret_only_after_the_exact_query_is_read_back() {
        let moved = Cell::new(false);
        assert_eq!(
            confirm_spotlight_query(
                "through",
                || {
                    let (location, length) = if moved.get() { (7, 0) } else { (4, 3) };
                    Some(("through".to_owned(), CFRange { location, length }))
                },
                || {
                    assert!(!moved.replace(true));
                    ax_write_may_have_applied(AX_ERROR_CANNOT_COMPLETE)
                },
            ),
            Some(())
        );
        assert!(moved.get());

        let mut snapshots = [
            (
                "through",
                CFRange {
                    location: 4,
                    length: 3,
                },
            ),
            (
                "different",
                CFRange {
                    location: 9,
                    length: 0,
                },
            ),
        ]
        .into_iter();
        assert_eq!(
            confirm_spotlight_query(
                "through",
                || snapshots
                    .next()
                    .map(|(value, range)| (value.to_owned(), range)),
                || panic!("the value changed before the caret move"),
            ),
            None
        );
    }

    #[test]
    fn acceptance_key_reaches_spotlight_only_after_replacing_its_inline_completion() {
        for key in [' ', 'x'] {
            let mut deferred = super::super::DeferredInput::default();
            let ticket = deferred.begin();
            deferred.events.push(key);
            let mut query = query_replacement(
                "thermal",
                CFRange {
                    location: 4,
                    length: 3,
                },
                "her",
                "hrough",
            )
            .unwrap();
            assert_eq!(query, "through");
            query.extend(deferred.finish(ticket).unwrap());
            assert_eq!(query, format!("through{key}"));
        }
    }
    #[test]
    fn spotlight_autocomplete_replacement_preserves_query_and_rejects_stale_text() {
        for (value, location, length, expected, replacement, wanted) in [
            ("ther", 4, 0, "her", "hrough", "through"),
            ("thermal", 4, 3, "her", "hrough", "through"),
            ("find thermal", 9, 3, "her", "hrough", "find through"),
            ("של thermal", 7, 3, "her", "hrough", "של through"),
            ("🙂 thermal", 7, 3, "her", "hrough", "🙂 through"),
            ("therx", 5, 0, "herx", "hroughx", "throughx"),
            (
                "find recieve thermal",
                16,
                4,
                "recieve the",
                "receive the",
                "find receive the",
            ),
        ] {
            assert_eq!(
                query_replacement(value, CFRange { location, length }, expected, replacement)
                    .as_deref(),
                Some(wanted)
            );
        }
        for (value, location, length) in [
            ("then", 4, 0),
            ("ther more", 4, 0),
            ("thermal", 3, 4),
            ("ther", -1, 0),
            ("ther", 4, 1),
        ] {
            assert!(
                query_replacement(value, CFRange { location, length }, "ther", "through").is_none()
            );
        }
    }
}

#[cfg(test)]
mod suffix_edit_tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn range_only_editors_use_absolute_offsets_without_reading_the_document() {
        for (expected, replacement) in [
            ("recieve ", "receive "),
            ("🙂akuo ", "🙂שלום "),
            ("keyboad ", "keyboard "),
            ("keyboard ", "keyboad "),
        ] {
            let start = 100_000;
            let caret = CFRange {
                location: start + expected.encode_utf16().count() as isize,
                length: 0,
            };
            let source = TextSource::suffix(caret, expected, replacement).unwrap();
            let selection = Cell::new(caret);
            let text = Cell::new(expected);
            replace_suffix(
                expected,
                replacement,
                || {
                    source
                        .read_suffix(selection.get(), |range| {
                            assert_eq!(range.location, start);
                            assert_eq!(range.length, text.get().encode_utf16().count() as isize);
                            Ok(CFString::new(text.get()))
                        })
                        .ok()
                },
                |_, full| {
                    selection.set(source.absolute(full)?);
                    Some(full)
                },
                |original, _, inserted| {
                    assert_eq!(original, expected);
                    assert_eq!(selection.get().location, start);
                    assert_eq!(selection.get().length, caret.location - start);
                    assert_eq!(inserted, replacement);
                    text.set(replacement);
                    selection.set(CFRange {
                        location: start + inserted.encode_utf16().count() as isize,
                        length: 0,
                    });
                    Some(())
                },
            )
            .unwrap();
            assert_eq!(text.get(), replacement);
        }
    }

    #[test]
    fn range_only_editors_reject_truncation_overflow_and_retargeting() {
        let caret = CFRange {
            location: 100_008,
            length: 0,
        };
        let source = TextSource::suffix(caret, "recieve ", "receive ").unwrap();
        assert!(source
            .read_suffix(caret, |_| Ok(CFString::new("recieve")))
            .is_err());
        assert!(TextSource::suffix(
            CFRange {
                location: 0,
                length: 0
            },
            "x",
            "y"
        )
        .is_none());
        assert!(TextSource::suffix(
            CFRange {
                location: isize::MAX,
                length: 0
            },
            "x",
            "yy"
        )
        .is_none());
        assert!(TextSource::suffix(
            CFRange {
                location: 4,
                length: 1
            },
            "x",
            "y"
        )
        .is_none());
        for location in [99_999, 100_009, isize::MAX] {
            assert!(source
                .read_suffix(
                    CFRange {
                        location,
                        length: 0
                    },
                    |_| panic!("read outside tracked span")
                )
                .is_err());
        }
        let reads = Cell::new(0);
        assert!(replace_suffix(
            "recieve ",
            "receive ",
            || {
                reads.set(reads.get() + 1);
                let location = if reads.get() == 1 {
                    caret.location
                } else {
                    caret.location + 100
                };
                source
                    .read_suffix(
                        CFRange {
                            location,
                            length: 0,
                        },
                        |_| Ok(CFString::new("recieve ")),
                    )
                    .ok()
            },
            |_, _| panic!("selection moved to another word"),
            |_, _, _| panic!("wrote after caret moved"),
        )
        .is_none());
    }

    #[test]
    fn space_and_caret_can_arrive_in_either_order() {
        for (first_text, first_position) in [("recieve ", 7), ("recieve", 8)] {
            let first = Cell::new(true);
            let selection = Cell::new(CFRange {
                location: 8,
                length: 0,
            });
            let value = Cell::new("recieve ");
            replace_suffix(
                "recieve ",
                "receive ",
                || {
                    if first.replace(false) {
                        Some((
                            first_text.to_owned(),
                            CFRange {
                                location: first_position,
                                length: 0,
                            },
                        ))
                    } else {
                        Some((value.get().to_owned(), selection.get()))
                    }
                },
                |range, _| {
                    selection.set(range);
                    Some(range)
                },
                |_, _, inserted| {
                    assert_eq!(inserted, "ei");
                    value.set("receive ");
                    Some(())
                },
            )
            .unwrap();
            assert_eq!(value.get(), "receive ");
            assert_eq!(selection.get().location, 8);
        }
    }

    #[test]
    fn busy_editor_snapshot_is_retried_without_repeating_the_edit() {
        let caret = CFRange {
            location: 8,
            length: 0,
        };
        let control = RefCell::new(("recieve ".to_owned(), caret));
        let timeout = Cell::new(true);
        let writes = Cell::new(0);
        replace_suffix(
            "recieve ",
            "receive ",
            || {
                retry_text_snapshot(|| {
                    if timeout.replace(false) {
                        return Err(AX_ERROR_CANNOT_COMPLETE);
                    }
                    Ok(control.borrow().clone())
                })
            },
            |range, _| {
                control.borrow_mut().1 = range;
                Some(range)
            },
            |_, _, _| {
                writes.set(writes.get() + 1);
                control.borrow_mut().0 = "receive ".to_owned();
                timeout.set(true);
                Some(())
            },
        )
        .unwrap();
        assert_eq!(writes.get(), 1);
        assert!(same_range(control.borrow().1, caret));

        for (status, expected_reads) in [
            (AX_ERROR_CANNOT_COMPLETE, 2),
            (AX_ERROR_ATTRIBUTE_UNSUPPORTED, 1),
        ] {
            let reads = Cell::new(0);
            assert!(retry_text_snapshot(|| {
                reads.set(reads.get() + 1);
                Err(status)
            })
            .is_none());
            assert_eq!(reads.get(), expected_reads);
        }
    }

    #[test]
    fn correction_waits_for_space_to_reach_the_editor() {
        let typed = "Keep this sentence. akuo";
        let control = RefCell::new((
            typed.to_owned(),
            CFRange {
                location: typed.len() as isize,
                length: 0,
            },
        ));
        let reads = Cell::new(0);
        replace_suffix(
            "akuo ",
            "שלום ",
            || {
                reads.set(reads.get() + 1);
                if reads.get() == 3 {
                    let mut control = control.borrow_mut();
                    control.0.push(' ');
                    control.1.location += 1;
                }
                Some(control.borrow().clone())
            },
            |range, _| {
                control.borrow_mut().1 = range;
                Some(range)
            },
            |_, range, inserted| {
                control.borrow_mut().0.replace_range(
                    range.location as usize..(range.location + range.length) as usize,
                    inserted,
                );
                Some(())
            },
        )
        .unwrap();
        assert_eq!(control.borrow().0, "Keep this sentence. שלום ");
    }

    #[test]
    fn smart_apostrophe_correction_and_undo_keep_the_editor_caret() {
        let prefix = "🙂 ";
        let control = RefCell::new((
            format!("{prefix}shouldve tail"),
            CFRange {
                location: 12,
                length: 0,
            },
        ));
        for (expected, replacement, displayed) in [
            ("shouldve ", "should've ", "should’ve "),
            ("should've ", "shouldve ", "shouldve "),
        ] {
            replace_suffix(
                expected,
                replacement,
                || Some(control.borrow().clone()),
                |range, _| {
                    control.borrow_mut().1 = range;
                    Some(range)
                },
                |_, range, inserted| {
                    assert_eq!(range.location, 9);
                    assert_eq!(
                        (range.length, inserted),
                        if expected == "shouldve " {
                            (0, "'")
                        } else {
                            (2, "v")
                        }
                    );
                    control.borrow_mut().0 = format!("{prefix}{displayed}tail");
                    Some(())
                },
            )
            .unwrap();
            assert_eq!(
                control.borrow().1.location,
                3 + displayed.encode_utf16().count() as isize
            );
        }
        for (actual, typed) in [
            ("dogs’", "dogs'"),
            ("‘x’", "'x'"),
            ("1’2", "1'2"),
            ("can‘t", "can't"),
        ] {
            assert!(!matches_typed(
                &actual.encode_utf16().collect::<Vec<_>>(),
                &typed.encode_utf16().collect::<Vec<_>>()
            ));
        }
    }

    #[test]
    fn busy_editor_can_publish_the_next_word_after_the_check_starts() {
        for visible in [
            "🙂 recie",
            "🙂 reciev",
            "🙂 recieve",
            "🙂 recieve ",
            "🙂 recieve n",
        ] {
            let caret = CFRange {
                location: visible.encode_utf16().count() as isize,
                length: 0,
            };
            let control = RefCell::new((format!("{visible}|"), caret));
            let reads = Cell::new(0);
            replace_suffix(
                "recieve ne",
                "receive ne",
                || {
                    reads.set(reads.get() + 1);
                    if reads.get() == 3 {
                        *control.borrow_mut() = (
                            "🙂 recieve\u{a0}ne|".into(),
                            CFRange {
                                location: 13,
                                length: 0,
                            },
                        );
                    }
                    Some(control.borrow().clone())
                },
                |range, _| {
                    control.borrow_mut().1 = range;
                    Some(range)
                },
                |_, range, inserted| {
                    assert_eq!((range.location, range.length, inserted), (6, 2, "ei"));
                    control.borrow_mut().0 = "🙂 receive\u{a0}ne|".into();
                    Some(())
                },
            )
            .unwrap();
            assert_eq!(control.borrow().1.location, 13);
        }
    }

    #[test]
    fn waiting_for_a_busy_editor_cannot_retarget_another_occurrence() {
        let first_read = Cell::new(true);
        assert!(replace_suffix(
            "recieve ne",
            "receive ne",
            || {
                let (value, pos) = if first_read.replace(false) {
                    ("one recieve n|", 13)
                } else {
                    ("two recieve ne|", 14)
                };
                Some((
                    value.to_owned(),
                    CFRange {
                        location: pos,
                        length: 0,
                    },
                ))
            },
            |_, _| panic!("selected a different occurrence"),
            |_, _, _| panic!("changed a different occurrence"),
        )
        .is_none());
    }

    #[test]
    fn rich_editor_spaces_match_only_inside_the_tracked_edit() {
        let original = "🙂 abc recieve\u{a0}tail";
        let control = RefCell::new((
            original.to_owned(),
            CFRange {
                location: 15,
                length: 0,
            },
        ));
        replace_suffix(
            "recieve ",
            "receive ",
            || Some(control.borrow().clone()),
            |range, _| {
                control.borrow_mut().1 = range;
                Some(range)
            },
            |_, range, inserted| {
                assert_eq!((range.location, range.length, inserted), (10, 2, "ei"));
                control.borrow_mut().0 = "🙂 abc receive\u{a0}tail".into();
                Some(())
            },
        )
        .unwrap();
        assert_eq!(control.borrow().1.location, 15);
        for separator in ["\t", "\n", "\u{2009}"] {
            assert!(suffix_range(
                &format!("🙂 abc recieve{separator}tail"),
                control.borrow().1,
                "recieve "
            )
            .is_none());
        }
    }

    #[test]
    fn selection_falls_back_only_if_the_native_setter_explicitly_refuses() {
        for (status, result, used_keys) in [
            (Some(0), Some(()), false),
            (Some(AX_ERROR_ATTRIBUTE_UNSUPPORTED), Some(()), true),
            (Some(AX_ERROR_NOT_IMPLEMENTED), Some(()), true),
            (Some(AX_ERROR_CANNOT_COMPLETE), Some(()), false),
            (Some(AX_ERROR_FAILURE), None, false),
            (None, None, false),
        ] {
            let mut native = true;
            let called = Cell::new(false);
            let select_with_keys = || {
                called.set(true);
                Some(())
            };
            assert_eq!(
                select_range(&mut native, || status, select_with_keys),
                result
            );
            assert_eq!(called.get(), used_keys);
            assert_eq!(native, !used_keys);
            if used_keys {
                called.set(false);
                assert_eq!(
                    select_range(
                        &mut native,
                        || panic!("retrying rejected setter"),
                        select_with_keys
                    ),
                    Some(())
                );
                assert!(called.get());
            }
        }
    }

    #[test]
    fn keyboard_fallback_stops_between_complete_pairs() {
        let valid = Cell::new(true);
        let mut posted = Vec::new();
        let result = post_key_pairs(
            &[1, 2, 3, 4],
            || valid.get(),
            |pair| {
                posted.extend_from_slice(pair);
                valid.set(false);
            },
        );
        assert_eq!(result, None);
        assert_eq!(posted, [1, 2]);
    }

    #[test]
    fn read_only_ranges_can_select_the_exact_suffix_in_either_direction() {
        let prefix = "Keep this sentence. akuo ";
        let value = format!("{prefix}next");
        let caret = CFRange {
            location: prefix.len() as isize,
            length: 0,
        };
        let target = suffix_range(&value, caret, "akuo ").unwrap();
        for backwards_is_right in [false, true] {
            let selection = Cell::new(caret);
            let direction = select_with_arrows(
                &value,
                caret,
                target,
                false,
                || Some((value.clone(), selection.get())),
                |right, shift| {
                    let mut range = selection.get();
                    if shift {
                        range.length += 1;
                        if right == backwards_is_right {
                            range.location -= 1;
                        }
                    } else {
                        assert_eq!(right, backwards_is_right);
                        range = caret;
                    }
                    selection.set(range);
                    Some(())
                },
            );
            assert_eq!(direction, Some(backwards_is_right));
            assert!(same_range(selection.get(), target));
        }
    }

    #[test]
    fn read_only_range_retries_when_first_arrow_cannot_move_at_text_edge() {
        let value = "Keep this sentence. שלום ";
        let caret = CFRange {
            location: value.encode_utf16().count() as isize,
            length: 0,
        };
        let target = suffix_range(value, caret, "שלום ").unwrap();
        let selection = Cell::new(caret);
        let mut arrows = Vec::new();
        let direction = select_with_arrows(
            value,
            caret,
            target,
            true,
            || Some((value.to_owned(), selection.get())),
            |right, shift| {
                assert!(shift);
                arrows.push(right);
                if !right {
                    let range = selection.get();
                    selection.set(CFRange {
                        location: range.location - 1,
                        length: range.length + 1,
                    });
                }
                Some(())
            },
        );
        assert_eq!(direction, Some(false));
        assert!(same_range(selection.get(), target));
        assert_eq!(arrows, [true, false, false, false, false, false]);
    }

    #[test]
    fn read_only_range_stops_after_unreadable_arrow_result() {
        let value = "שלום ";
        let caret = CFRange {
            location: value.encode_utf16().count() as isize,
            length: 0,
        };
        let target = suffix_range(value, caret, value).unwrap();
        let mut snapshot_unavailable = true;
        let mut arrows = Vec::new();
        assert!(select_with_arrows(
            value,
            caret,
            target,
            true,
            || {
                if std::mem::take(&mut snapshot_unavailable) {
                    return None;
                }
                Some((value.to_owned(), caret))
            },
            |right, shift| {
                arrows.push((right, shift));
                Some(())
            },
        )
        .is_none());
        assert_eq!(arrows, [(true, true)]);
    }

    #[test]
    fn read_only_ranges_restore_the_caret_after_an_oversized_selection() {
        let value = "Keep this sentence. akuo ";
        let caret = CFRange {
            location: value.len() as isize,
            length: 0,
        };
        let target = suffix_range(value, caret, "akuo ").unwrap();
        let selection = Cell::new(caret);
        assert!(select_with_arrows(
            value,
            caret,
            target,
            false,
            || Some((value.to_owned(), selection.get())),
            |_, shift| {
                selection.set(if shift {
                    CFRange {
                        location: 0,
                        length: caret.location,
                    }
                } else {
                    caret
                });
                Some(())
            },
        )
        .is_none());
        assert!(same_range(selection.get(), caret));
    }

    #[test]
    fn correction_replaces_only_selected_suffix_and_confirms_utf16_caret() {
        for (expected, replacement) in [
            ("recieve ", "receive "),
            ("akuo ", "שלום "),
            ("שלום ", "akuo "),
            ("תודדה, ", "תודה, "),
            ("word ", "a much longer expansion than one Unicode event "),
            ("שָׁלוֹם ", "שלום "),
            ("recieve next ", "receive next "),
            ("word", ""),
        ] {
            let prefix = "Keep this sentence. 🙂\n";
            let original = format!("{prefix}{expected}untouched");
            let caret = CFRange {
                location: format!("{prefix}{expected}").encode_utf16().count() as isize,
                length: 0,
            };
            let control = RefCell::new((original, caret));
            replace_suffix(
                expected,
                replacement,
                || Some(control.borrow().clone()),
                |range, _| {
                    control.borrow_mut().1 = range;
                    Some(range)
                },
                |_, range, inserted| {
                    let mut control = control.borrow_mut();
                    assert!(same_range(control.1, range));
                    let mut units: Vec<_> = control.0.encode_utf16().collect();
                    units.splice(
                        range.location as usize..(range.location + range.length) as usize,
                        inserted.encode_utf16(),
                    );
                    control.0 = String::from_utf16(&units).unwrap();
                    Some(())
                },
            )
            .unwrap();
            let control = control.borrow();
            assert_eq!(control.0, format!("{prefix}{replacement}untouched"));
            assert!(same_range(
                control.1,
                CFRange {
                    location: format!("{prefix}{replacement}").encode_utf16().count() as isize,
                    length: 0,
                }
            ));
        }
    }

    #[test]
    fn continuous_typing_and_undo_keep_the_following_word_and_caret() {
        let caret = CFRange {
            location: 15,
            length: 0,
        };
        for writable_range in [true, false] {
            let control = RefCell::new(("🙂 recieve the!|".to_owned(), caret));
            for (expected, replacement, changed) in [
                ("recieve the!", "receive the!", "ei"),
                ("receive the!", "recieve the!", "ie"),
            ] {
                let confirmed = Cell::new(false);
                replace_suffix(
                    expected,
                    replacement,
                    || {
                        assert!(
                            !confirmed.get(),
                            "redundant read after text and caret matched"
                        );
                        let snapshot = control.borrow().clone();
                        confirmed.set(
                            snapshot.0 == format!("🙂 {replacement}|")
                                && same_range(snapshot.1, caret),
                        );
                        Some(snapshot)
                    },
                    |narrow, full| {
                        let range = if writable_range { narrow } else { full };
                        control.borrow_mut().1 = range;
                        Some(range)
                    },
                    |original, range, inserted| {
                        let mut units: Vec<_> = original.encode_utf16().collect();
                        let start = range.location as usize;
                        let end = start + range.length as usize;
                        if writable_range {
                            assert_eq!((start, end, inserted), (6, 8, changed));
                        } else {
                            assert_eq!((start, end, inserted), (3, 15, replacement));
                        }
                        units.splice(start..end, inserted.encode_utf16());
                        *control.borrow_mut() = (
                            String::from_utf16(&units).unwrap(),
                            CFRange {
                                location: range.location + inserted.encode_utf16().count() as isize,
                                length: 0,
                            },
                        );
                        Some(())
                    },
                )
                .unwrap();
                assert!(confirmed.get());
                let (value, restored) = &*control.borrow();
                assert_eq!(value, &format!("🙂 {replacement}|"));
                assert!(same_range(*restored, caret));
            }
        }
    }

    #[test]
    fn stale_or_oversized_edits_never_select_or_write() {
        let reads = Cell::new(0);
        assert!(replace_suffix(
            "recieve ",
            "receive ",
            || {
                reads.set(reads.get() + 1);
                Some((
                    if reads.get() == 1 {
                        "earlier recieve next"
                    } else {
                        "earlier receive next"
                    }
                    .to_owned(),
                    CFRange {
                        location: 16,
                        length: 0,
                    },
                ))
            },
            |_, _| panic!("stale snapshot changed selection"),
            |_, _, _| panic!("stale snapshot wrote text"),
        )
        .is_none());
        for (expected, replacement) in [
            ("recieve ", "receive ".to_owned()),
            ("receive ", "x".repeat(engine::MAX_SELECTION_BYTES)),
        ] {
            assert!(replace_suffix(
                expected,
                &replacement,
                || Some((
                    "earlier receive next".to_owned(),
                    CFRange {
                        location: 16,
                        length: 0
                    }
                )),
                |_, _| panic!("invalid edit changed selection"),
                |_, _, _| panic!("invalid edit wrote text"),
            )
            .is_none());
        }
    }

    #[test]
    fn ignored_or_wrong_selection_never_writes_even_if_selected_text_matches() {
        let prefix = "Keep this sentence. akuo ";
        let original = format!("{prefix}akuo ");
        let end = original.encode_utf16().count() as isize;
        for wrong_range in [
            Some(CFRange {
                location: end - 10,
                length: 5,
            }),
            Some(CFRange {
                location: 0,
                length: end,
            }),
            None,
        ] {
            let caret = CFRange {
                location: end,
                length: 0,
            };
            let control = RefCell::new((original.clone(), caret));
            let writes = Cell::new(0);
            assert!(replace_suffix(
                "akuo ",
                "שלום ",
                || Some(control.borrow().clone()),
                |range, _| {
                    if let Some(range) = wrong_range {
                        control.borrow_mut().1 = range;
                    }
                    ax_write_may_have_applied(AX_ERROR_CANNOT_COMPLETE).map(|_| range)
                },
                |_, _, _| {
                    writes.set(writes.get() + 1);
                    Some(())
                },
            )
            .is_none());
            assert_eq!(writes.get(), 0);
            assert_eq!(control.borrow().0, original);
        }
    }

    #[test]
    fn failed_noop_or_partial_write_never_retries_or_moves_caret_past_text() {
        for (after, success) in [
            ("earlier recieve next", true),
            ("earlier rece next", true),
            ("earlier receive next", false),
            ("earlier rece next", false),
        ] {
            let original = "earlier recieve next".to_owned();
            let caret = CFRange {
                location: 16,
                length: 0,
            };
            let control = RefCell::new((original.clone(), caret));
            let selections = RefCell::new(Vec::new());
            let writes = Cell::new(0);
            assert!(replace_suffix(
                "recieve ",
                "receive ",
                || Some(control.borrow().clone()),
                |range, _| {
                    selections.borrow_mut().push(range);
                    control.borrow_mut().1 = range;
                    Some(range)
                },
                |_, _, _| {
                    writes.set(writes.get() + 1);
                    control.borrow_mut().0 = after.to_owned();
                    success.then_some(())
                },
            )
            .is_none());
            assert_eq!(writes.get(), 1);
            assert_eq!(control.borrow().0, after);
            if after == original {
                assert_eq!(selections.borrow().len(), 2);
                assert!(same_range(control.borrow().1, caret));
            } else {
                assert_eq!(selections.borrow().len(), 1);
            }
        }
    }

    #[test]
    fn delayed_write_is_confirmed_before_caret_moves_and_input_resumes() {
        let caret = CFRange {
            location: 16,
            length: 0,
        };
        let control = RefCell::new(("earlier recieve next".to_owned(), caret));
        let pending = Cell::new(false);
        let reads = Cell::new(0);
        let mut native = true;
        replace_suffix(
            "recieve ",
            "a longer correction ",
            || {
                if pending.get() {
                    reads.set(reads.get() + 1);
                    if reads.get() == 3 {
                        control.borrow_mut().0 = "earlier a longer correction next".to_owned();
                        pending.set(false);
                    }
                }
                Some(control.borrow().clone())
            },
            |range, _| {
                assert!(!pending.get(), "caret moved before write landed");
                select_range(
                    &mut native,
                    || {
                        control.borrow_mut().1 = range;
                        Some(AX_ERROR_CANNOT_COMPLETE)
                    },
                    || panic!("timed-out selection was already applied"),
                )
                .map(|_| range)
            },
            |_, _, _| {
                pending.set(true);
                ax_write_may_have_applied(AX_ERROR_CANNOT_COMPLETE)
            },
        )
        .unwrap();
        assert_eq!(reads.get(), 3);
        assert_eq!(control.borrow().0, "earlier a longer correction next");
        assert!(same_range(
            control.borrow().1,
            CFRange {
                location: 28,
                length: 0
            }
        ));
    }

    #[test]
    fn losing_focus_after_selection_cancels_write_and_caret_restore() {
        let valid = Cell::new(true);
        let selections = Cell::new(0);
        let writes = Cell::new(0);
        assert!(replace_suffix(
            "recieve ",
            "receive ",
            || valid.get().then(|| (
                "earlier recieve next".to_owned(),
                CFRange {
                    location: 16,
                    length: 0
                }
            )),
            |range, _| {
                selections.set(selections.get() + 1);
                valid.set(false);
                Some(range)
            },
            |_, _, _| {
                writes.set(writes.get() + 1);
                Some(())
            },
        )
        .is_none());
        assert_eq!(selections.get(), 1);
        assert_eq!(writes.get(), 0);
    }
}

#[test]
fn bulk_snapshot_checks_both_types_and_preserves_utf16_offsets() {
    let range = CFRange {
        location: 3,
        length: 4,
    };
    let selection = unsafe {
        let value = AXValueCreate(4, (&range as *const CFRange).cast());
        assert!(!value.is_null());
        CFType::wrap_under_create_rule(value)
    };
    let text = CFString::new("🙂 שלום").as_CFType();
    let read = |items: &[CFType]| decode_snapshot(&CFArray::from_CFTypes(items));
    let (value, caret) = read(&[text.clone(), selection.clone()]).unwrap();
    assert_eq!(value.as_deref(), Some("🙂 שלום"));
    assert!(same_range(caret, range));
    assert!(read(std::slice::from_ref(&text)).is_err());
    assert!(read(&[selection.clone(), text.clone()]).is_err());
    assert!(read(&[text.clone(), text]).is_err());
    let oversized = CFString::new(&"א".repeat(engine::MAX_SELECTION_BYTES / 2 + 1));
    assert!(read(&[oversized.as_CFType(), selection])
        .unwrap()
        .0
        .is_none());
}
