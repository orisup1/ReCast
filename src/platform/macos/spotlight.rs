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
    observe_edit(snapshot, |text, range| Some(matches(text, range)))
}

// A missing result cancels the wait. Only a pending, compatible snapshot
// may be followed by another read.
fn observe_edit(
    snapshot: &mut impl FnMut() -> Option<(String, CFRange)>,
    mut matches: impl FnMut(&str, CFRange) -> Option<bool>,
) -> Result<(String, CFRange), EditObservationError> {
    let start = std::time::Instant::now();
    let timing = crate::timing::injection();
    loop {
        let (current, selection) = snapshot().ok_or(EditObservationError::Unavailable)?;
        if matches(&current, selection).ok_or(EditObservationError::Unavailable)? {
            return Ok((current, selection));
        }
        if !crate::timing::pause_for_poll(start, timing.held_release_timeout, timing.held_poll) {
            return Err(EditObservationError::TimedOut);
        }
    }
}

// Only the selection is pending here. A host edit invalidates the transaction
// immediately, even if the original text later reappears at the same offset.
fn confirm_selection(
    snapshot: &mut impl FnMut() -> Option<(String, CFRange)>,
    value: &str,
    previous: CFRange,
    range: CFRange,
) -> Option<()> {
    let (current, observed) = wait_for_edit(snapshot, |current, selection| {
        current != value || !same_range(selection, previous) || same_range(selection, range)
    })
    .ok()?;
    (current == value && same_range(observed, range)).then_some(())
}

// Keep the source and coordinate system fixed for the entire transaction.
// Large documents and editors without AXValue only need to expose the tracked
// suffix. Their selection and caret are still absolute UTF-16 offsets.
#[derive(Clone, Copy)]
enum TextSource {
    Document,
    Suffix {
        start: isize,
        before: isize,
        after: isize,
        trailing: isize,
        writing: bool,
    },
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
        let after = replacement.encode_utf16().count() as isize;
        start.checked_add(before.max(after))?;
        (start >= 0).then_some(Self::Suffix {
            start,
            before,
            after,
            writing: false,
            trailing: 0,
        })
    }

    fn with_change(mut self, change: &SuffixChange<'_>) -> Self {
        if let Self::Suffix {
            before,
            after,
            trailing,
            ..
        } = &mut self
        {
            // Both interior endpoints must be distinct from either full
            // caret. Otherwise an old position could look like a new one.
            let kept = change.trailing.encode_utf16().count() as isize;
            *trailing = if kept > (*before - *after).abs() {
                kept
            } else {
                0
            };
        }
        self
    }

    fn writing(mut self) -> Self {
        if let Self::Suffix { writing, .. } = &mut self {
            *writing = true;
        }
        self
    }

    fn edit_range(self, preferred: CFRange, tail: CFRange) -> CFRange {
        match self {
            Self::Suffix { trailing: 0, .. } => tail,
            _ => preferred,
        }
    }

    fn absolute(self, mut range: CFRange) -> Option<CFRange> {
        if let Self::Suffix {
            start,
            before,
            after,
            ..
        } = self
        {
            let limit = before.max(after);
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
        let Self::Suffix {
            start,
            before,
            after,
            trailing,
            writing,
        } = self
        else {
            return Err(AX_ERROR_FAILURE);
        };
        if selection.location < start || selection.length < 0 {
            return Err(AX_ERROR_FAILURE);
        }
        selection.location -= start;
        // A moved caret cannot authorize reading into the following text
        // before the application has been asked to insert anything.
        let after = if writing { after } else { before };
        let length = selection
            .location
            .checked_add(selection.length)
            .filter(|&n| n <= before.max(after))
            .ok_or(AX_ERROR_FAILURE)?;
        // AX reports the selection end during a narrow edit. Include the
        // unchanged tail in verification without selecting or retyping it.
        // Keep the original window anchored even if the editor is busy.
        let length = if length == before - trailing {
            before
        } else if length == after - trailing {
            after
        } else {
            length
        };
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

// A first tap is read-only. Revalidate the whole tracked suffix and caret
// before revealing the old spelling, including after a previous undo.
pub(super) fn undo_matches(focus: &Focus, start: isize, expected: &str) -> bool {
    if ax_attribute(focus, "AXSubrole")
        .and_then(|value| value.downcast::<CFString>())
        .is_some_and(|role| role == "AXSecureTextField")
    {
        return false;
    }
    let length = expected.encode_utf16().count() as isize;
    let caret = || {
        selected_range(focus)
            .is_some_and(|r| r.length == 0 && start.checked_add(length) == Some(r.location))
    };
    if !caret() {
        return false;
    }
    let range = CFRange {
        location: start,
        length,
    };
    match range_text(focus, range) {
        Ok(text) => {
            matches_typed(
                &text.to_string().encode_utf16().collect::<Vec<_>>(),
                &expected.encode_utf16().collect::<Vec<_>>(),
            ) && caret()
        }
        Err(_) => document_snapshot(focus)
            .ok()
            .is_some_and(|(value, selection)| {
                value
                    .and_then(|text| suffix_range(&text, selection, expected))
                    .is_some_and(|found| same_range(range, found))
            }),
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
fn copy_attributes(focus: &Focus, attributes: &[CFString]) -> Result<CFArray<CFType>, i32> {
    let names = CFArray::from_CFTypes(attributes);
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
        0 if !values.is_null() => Ok(unsafe { CFArray::<CFType>::wrap_under_create_rule(values) }),
        0 => Err(AX_ERROR_FAILURE),
        error => Err(error),
    }
}

fn document_snapshot(focus: &Focus) -> Result<(Option<String>, CFRange), i32> {
    match copy_attributes(
        focus,
        &[
            CFString::new("AXValue"),
            CFString::new("AXSelectedTextRange"),
        ],
    ) {
        Ok(values) => decode_snapshot(&values),
        // Older controls and range-only editors may lack a bulk reader or AXValue.
        Err(AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NO_VALUE | AX_ERROR_NOT_IMPLEMENTED) => {
            Ok((document_value(focus)?, read_selected_range(focus)?))
        }
        Err(error) => Err(error),
    }
}

fn selected_matches(selected: CFString, original: &str, range: CFRange) -> bool {
    if selected.char_len() != range.length {
        return false;
    }
    let units: Vec<_> = original
        .encode_utf16()
        .skip(range.location as usize)
        .take(range.length as usize)
        .collect();
    matches_typed(
        &selected.to_string().encode_utf16().collect::<Vec<_>>(),
        &units,
    )
}

// Recheck all three attributes together while the temporary selection is
// visible. Never use a stale or malformed reply to authorize a second try.
fn verify_write_snapshot(
    values: &CFArray<CFType>,
    original: &str,
    previous: CFRange,
    range: CFRange,
) -> Option<bool> {
    let observed = decode_range(&*values.get(2)?).ok()?;
    let selected = values.get(0)?.downcast::<CFString>()?;
    let value = values.get(1)?.downcast::<CFString>()?;
    if values.len() != 3 || bounded_document(value)? != original {
        return None;
    }
    if same_range(observed, range) {
        return selected_matches(selected, original, range).then_some(true);
    }
    // Only the unchanged, pre-selection caret is a reason to keep waiting.
    (same_range(observed, previous) && selected.char_len() == 0).then_some(false)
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
                    confirm_selection(&mut snapshot, value, current, caret)?;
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
            confirm_selection(&mut snapshot, value, next, caret)?;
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
    fn between(expected: &str, replacement: &'a str, method: EditMethod) -> Self {
        let mut start = super::super::shared_prefix(expected, replacement).len();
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
        if method != EditMethod::Native && start == end {
            let left = replacement[..start].chars().next_back();
            let right = replacement[end..].chars().next();
            // Repeating Space or an apostrophe can trigger a composer's own
            // completion or change a smart quote. Prefer a letter in the word.
            let prefer_left = method == EditMethod::TypeInRange
                && left.is_some_and(char::is_alphabetic)
                && right.is_some_and(|ch| !ch.is_alphanumeric());
            if let Some(ch) = right.filter(|_| !prefer_left) {
                end += ch.len_utf8();
            } else if let Some(ch) = left {
                start -= ch.len_utf8();
            }
        }
        Self {
            leading: &replacement[..start],
            inserted: &replacement[start..end],
            trailing: &replacement[end..],
        }
    }

    // Arrow selection can only extend back from the current caret.
    fn tail(&self, full: CFRange) -> CFRange {
        let leading = self.leading.encode_utf16().count() as isize;
        CFRange {
            location: full.location + leading,
            length: full.length - leading,
        }
    }

    fn range(&self, full: CFRange) -> CFRange {
        let mut range = self.tail(full);
        range.length -= self.trailing.encode_utf16().count() as isize;
        range
    }
}

struct MatchedSuffix {
    original: String,
    caret: CFRange,
    full: CFRange,
}

fn match_suffix(
    expected: &str,
    mut snapshot: impl FnMut() -> Option<(String, CFRange)>,
) -> Option<MatchedSuffix> {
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
        (original, caret) = observe_edit(&mut snapshot, |value, range| {
            let position = usize::try_from(range.location).ok()?;
            if range.length != 0 || !(pos..=end).contains(&position) {
                return None;
            }
            let current: Vec<_> = value.encode_utf16().collect();
            // A newly selected range or a changed surrounding sentence must
            // not authorize an edit even if the old word reappears later.
            if !current.starts_with(&before[..start])
                || current.len() > end + before.len() - pos
                || !(current.ends_with(&before[pos..])
                    || (text_ahead && current.ends_with(&before[end..])))
            {
                return None;
            }
            Some(
                position == end
                    && (current.get(end..) == Some(&before[pos..])
                        || (text_ahead && current.get(end..) == before.get(end..)))
                    && current
                        .get(start..end)
                        .is_some_and(|body| matches_typed(body, &typed)),
            )
        })
        .ok()?;
        suffix_range(&original, caret, expected)?
    };
    Some(MatchedSuffix {
        original,
        caret,
        full,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum EditMethod {
    Native,
    TypeInRange,
    SelectWithArrows,
}

impl EditMethod {
    fn keyboard(native_range: bool) -> Self {
        if native_range {
            Self::TypeInRange
        } else {
            Self::SelectWithArrows
        }
    }
}

// Prepare the expected document and literal input before delaying physical
// keys. A fresh snapshot still has to match after the event-tap handoff.
struct PreparedSuffix {
    matched: MatchedSuffix,
    source: TextSource,
    preferred: CFRange,
    tail: CFRange,
    inserted: std::ops::Range<usize>,
    wanted: (String, Vec<u16>),
}

impl MatchedSuffix {
    fn prepare(
        self,
        expected: &str,
        replacement: &str,
        source: TextSource,
        method: EditMethod,
    ) -> Option<PreparedSuffix> {
        let change = SuffixChange::between(expected, replacement, method);
        let source = source.with_change(&change);
        // When the reader cannot distinguish an interior caret, literal
        // input has to include the tail anyway. Keep the entire prefix.
        let change = if method == EditMethod::TypeInRange
            && matches!(source, TextSource::Suffix { trailing: 0, .. })
            && !change.trailing.is_empty()
        {
            SuffixChange::between(expected, replacement, EditMethod::SelectWithArrows)
        } else {
            change
        };
        let tail = change.tail(self.full);
        let preferred = match method {
            EditMethod::SelectWithArrows => tail,
            _ => source.edit_range(change.range(self.full), tail),
        };
        let start = change.leading.len();
        let end = if same_range(preferred, tail) {
            replacement.len()
        } else {
            start + change.inserted.len()
        };
        let wanted = wanted_text(&self.original, preferred, &replacement[start..end])?;
        Some(PreparedSuffix {
            matched: self,
            source,
            preferred,
            tail,
            inserted: start..end,
            wanted,
        })
    }
}

// Preserve rich-text spaces and smart apostrophes outside the selected range.
fn wanted_text(original: &str, range: CFRange, inserted: &str) -> Option<(String, Vec<u16>)> {
    let mut units: Vec<_> = original.encode_utf16().collect();
    units.splice(
        range.location as usize..(range.location + range.length) as usize,
        inserted.encode_utf16(),
    );
    let wanted = String::from_utf16(&units).ok()?;
    (wanted.len() <= engine::MAX_SELECTION_BYTES).then_some((wanted, units))
}

fn apply_suffix<S: FnMut() -> Option<(String, CFRange)>>(
    prepared: PreparedSuffix,
    expected: &str,
    replacement: &str,
    mut snapshot: S,
    mut select: impl FnMut(CFRange, CFRange) -> Option<CFRange>,
    verify: impl FnOnce(&mut S, &str, CFRange, CFRange) -> Option<()>,
    write: impl FnOnce(&str, CFRange, &str) -> Option<()>,
) -> Option<()> {
    let PreparedSuffix {
        matched:
            MatchedSuffix {
                original,
                caret,
                full,
            },
        source,
        preferred,
        tail,
        inserted,
        wanted,
    } = prepared;
    if expected == replacement {
        return Some(());
    }
    let collapsed = CFRange {
        location: full.location + replacement.encode_utf16().count() as isize,
        length: 0,
    };
    let mut requested = None;
    let result = (|| {
        let (current, range) = snapshot()?;
        if current != original || !same_range(range, caret) {
            return None;
        }
        requested = Some(preferred);
        let selected = if same_range(preferred, caret) {
            // Completing a prefix already at the caret needs no selection.
            caret
        } else {
            select(preferred, tail)?
        };
        let (inserted, (wanted, units)) = if same_range(selected, preferred) {
            (&replacement[inserted], wanted)
        } else if same_range(selected, tail) {
            // An advertised writable range was explicitly refused.
            let inserted = &replacement[inserted.start..];
            (inserted, wanted_text(&original, tail, inserted)?)
        } else {
            return None;
        };
        requested = Some(selected);
        verify(&mut snapshot, &original, caret, selected)?;
        write(&original, selected, inserted)?;
        // Confirm the text that actually reached the editor before moving the caret.
        let start = selected.location as usize;
        let inserted_len = inserted.encode_utf16().count();
        let end = start + inserted_len;
        let (applied, after) = observe_edit(&mut snapshot, |text, _| {
            if text == wanted {
                return Some(true);
            }
            if text == original {
                return Some(false);
            }
            let actual: Vec<_> = text.encode_utf16().collect();
            // A composer can publish any prefix of the insertion. A change
            // outside the selection, however, belongs to the host. A range
            // reader may temporarily expose only part of the unchanged tail.
            if matches!(source, TextSource::Document)
                && (actual.len() < start + (units.len() - end)
                    || !actual.starts_with(&units[..start])
                    || !actual.ends_with(&units[end..]))
            {
                requested = None;
                return None;
            }
            Some(
                actual.len() == units.len()
                    && actual[..start] == units[..start]
                    && matches_typed(
                        &actual[full.location as usize..collapsed.location as usize],
                        &units[full.location as usize..collapsed.location as usize],
                    )
                    && actual[end..] == units[end..],
            )
        })
        .ok()?;
        if same_range(after, collapsed) {
            return Some(());
        }
        // A host can move the selection independently of a successful write.
        // Restore only from our range, its edit boundaries or the old caret.
        let inserted_len = inserted_len as isize;
        let on_edit = after.location == selected.location
            && (after.length == 0
                || after.length == selected.length
                || after.length == inserted_len);
        let at_edge = after.length == 0
            && (after.location == selected.location + inserted_len
                || after.location == selected.location + selected.length);
        if !on_edit && !at_edge && !same_range(after, caret) {
            return None;
        }
        select(collapsed, collapsed)?;
        confirm_selection(&mut snapshot, &applied, after, collapsed)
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

// Keep typing live while the editor catches up. The event tap arms the
// hold only if the keys still match, including keys typed while dispatching
// to the main queue. A Backspace can shorten the suffix, so bound retries
// independently of the current word length.
fn freeze_edit<T>(
    capture: impl Fn() -> Option<WordEdit>,
    mut read: impl FnMut(&WordEdit) -> Option<T>,
    mut freeze: impl FnMut(&[Typed]) -> Option<()>,
) -> Option<(WordEdit, T)> {
    let mut edit = capture()?;
    for _ in 0..=crate::types::MAX_WORD_KEYS {
        if let Some(matched) = read(&edit) {
            if freeze(&edit.buffered).is_some() {
                return Some((edit, matched));
            }
        }
        let next = capture()?;
        if next.buffered == edit.buffered || next.buffered.len() > crate::types::MAX_WORD_KEYS {
            return None;
        }
        edit = next;
    }
    None
}

/// Confirm the exact selection before writing through accessibility or keyboard input.
pub(super) fn replace_expected_suffix(
    engine: &Engine<Mac>,
    focus: &Focus,
    app: Option<&str>,
    capture: impl Fn() -> Option<WordEdit>,
    generation: u64,
    stage: &Cell<&'static str>,
) -> Option<(Vec<Typed>, Option<isize>)> {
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
    let composer = matches!(
        app,
        Some(
            T3_BUNDLE_ID | "net.whatsapp.WhatsApp" | "app.zen-browser.zen" | "org.mozilla.firefox"
        )
    ) || exposes_dom_attributes(focus);
    let can_write = native_range && settable(&text_attribute);
    let source = Cell::new(None);
    stage.set("could not read editor text and caret");
    enum Delivery {
        Native(CFString),
        Keyboard(Vec<DeferredEvent>),
    }
    let (edit, (prepared, delivery)) = freeze_edit(
        capture,
        |edit| {
            source.set(None);
            let matched = match_suffix(&edit.expected, || {
                // Stop waiting for an obsolete caret as soon as typing advances.
                if !engine.can_defer_input(generation, Some(&edit.buffered)) {
                    return None;
                }
                let value = text_snapshot(
                    engine,
                    focus,
                    generation,
                    &source,
                    Some((&edit.expected, &edit.replacement)),
                )?;
                stage.set("typed text or caret did not match");
                Some(value)
            })?;
            let method = if can_write && (!composer || edit.replacement.is_empty()) {
                EditMethod::Native
            } else {
                EditMethod::keyboard(native_range)
            };
            let prepared =
                matched.prepare(&edit.expected, &edit.replacement, source.get()?, method)?;
            let planned_text = &edit.replacement[prepared.inserted.clone()];
            let delivery = if method == EditMethod::Native {
                Delivery::Native(CFString::new(planned_text))
            } else if planned_text.is_empty() {
                return None;
            } else {
                Delivery::Keyboard(text_events(planned_text, composer)?)
            };
            Some((prepared, delivery))
        },
        |keys| begin_injection(engine, generation, Some(keys)),
    )?;
    let expected = edit.expected.as_str();
    let replacement = edit.replacement.as_str();
    let full = prepared.matched.full;
    let caret = prepared.matched.caret;
    let snapshot = || text_snapshot(engine, focus, generation, &source, None);
    // Confirm the selection and the exact text it covers in the same AX
    // reply. The final focus check still happens immediately before writing.
    let verify_selection = |original: &str, previous: CFRange, range: CFRange| {
        if let TextSource::Document = source.get()? {
            let attributes = [
                text_attribute.clone(),
                CFString::new("AXValue"),
                range_attribute.clone(),
            ];
            let timing = crate::timing::injection();
            let started = std::time::Instant::now();
            loop {
                if !engine.replacement_valid_for(generation, focus) {
                    return None;
                }
                match copy_attributes(focus, &attributes) {
                    Ok(values) => {
                        if verify_write_snapshot(&values, original, previous, range)? {
                            return Some(());
                        }
                        if !crate::timing::pause_for_poll(
                            started,
                            timing.held_release_timeout,
                            timing.held_poll,
                        ) {
                            return None;
                        }
                    }
                    Err(
                        AX_ERROR_ATTRIBUTE_UNSUPPORTED
                        | AX_ERROR_NO_VALUE
                        | AX_ERROR_NOT_IMPLEMENTED
                        | AX_ERROR_CANNOT_COMPLETE,
                    ) => break,
                    Err(_) => return None,
                }
            }
        }
        // Older and range-only fields keep the independent selection check.
        if !same_range(previous, range) {
            let mut read = snapshot;
            confirm_selection(&mut read, original, previous, range)?;
        }
        if let Some(selected) = ax_attribute(focus, "AXSelectedText") {
            if !selected_matches(selected.downcast::<CFString>()?, original, range) {
                return None;
            }
        }
        let (value, selection) = snapshot()?;
        (value == original && same_range(selection, range)).then_some(())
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
    let mut select_with_keys = |range: CFRange, planned_tail: CFRange| {
        let (value, caret) = snapshot()?;
        if range.length == 0 {
            if caret.length == 0 || caret.location.checked_add(caret.length)? != range.location {
                return None;
            }
            return arrow(!selection_direction.take()?, false);
        }
        if !same_range(range, planned_tail)
            || !same_range(suffix_range(&value, caret, expected)?, full)
        {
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
    let mut prepared = prepared;
    let mut delivery = delivery;
    loop {
        let prepared_source = prepared.source;
        source.set(Some(prepared_source));
        let planned_tail = prepared.tail;
        let planned_range = prepared.preferred;
        let mut refused_deletion = None;
        let applied = apply_suffix(
            prepared,
            expected,
            replacement,
            snapshot,
            |preferred, tail| {
                stage.set("could not confirm editor selection or caret");
                select_range(
                    &mut native_range,
                    || set_native_range(preferred),
                    || select_with_keys(tail, planned_tail),
                )?;
                Some(if native_range { preferred } else { tail })
            },
            |_, original, previous, range| verify_selection(original, previous, range),
            |original, range, inserted| {
                stage.set("editor did not confirm replacement");
                // Check focus once immediately before each write, including the
                // first key pair of a composer edit or an append without selection.
                let begin_write = || {
                    if !engine.replacement_valid_for(generation, focus) {
                        return false;
                    }
                    engine.injector.store(true, Ordering::Relaxed);
                    true
                };
                if let Delivery::Native(ref planned) = delivery {
                    let replacement_value = if same_range(range, planned_range) {
                        planned.clone()
                    } else {
                        CFString::new(inserted)
                    };
                    if !begin_write() {
                        return None;
                    }
                    let status = unsafe {
                        AXUIElementSetAttributeValue(
                            focus.0,
                            text_attribute.as_concrete_TypeRef(),
                            replacement_value.as_CFTypeRef(),
                        )
                    };
                    if !matches!(
                        status,
                        AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NOT_IMPLEMENTED
                    ) {
                        ax_write_may_have_applied(status)?;
                        source.set(Some(source.get()?.writing()));
                        return Some(());
                    }
                    if inserted.is_empty() {
                        // A literal key cannot type an empty string. Only an explicit
                        // refusal permits a new selection, never a timeout or mismatch.
                        refused_deletion = Some(MatchedSuffix {
                            original: original.to_owned(),
                            caret,
                            full,
                        });
                        return None;
                    }
                }
                let events = match delivery {
                    Delivery::Keyboard(events) if same_range(range, planned_range) => events,
                    _ => {
                        // A native setter explicitly refused. Prepare the literal fallback
                        // for the range actually selected, then revalidate before posting.
                        let fallback = text_events(inserted, composer)?;
                        let (value, selection) = snapshot()?;
                        if value != original || !same_range(selection, range) {
                            return None;
                        }
                        fallback
                    }
                };
                post_key_pairs(&events, begin_write, post_events)?;
                source.set(Some(source.get()?.writing()));
                Some(())
            },
        );
        let Some(matched) = refused_deletion else {
            return applied.map(|()| {
                let start = prepared_source.absolute(full).map(|range| range.location);
                (edit.buffered, start)
            });
        };
        // apply_suffix restores our selection on refusal. The literal plan
        // rechecks the original document and caret before changing either one.
        prepared = matched.prepare(
            expected,
            replacement,
            source.get()?,
            EditMethod::keyboard(native_range),
        )?;
        let literal = &replacement[prepared.inserted.clone()];
        if literal.is_empty() {
            return None;
        }
        delivery = Delivery::Keyboard(text_events(literal, composer)?);
    }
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
) -> Option<isize> {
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
        let start = range.location - expected.encode_utf16().count() as isize;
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
        )?;
        Some(start)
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

    fn replace_suffix(
        expected: &str,
        replacement: &str,
        mut snapshot: impl FnMut() -> Option<(String, CFRange)>,
        select: impl FnMut(CFRange, CFRange) -> Option<CFRange>,
        write: impl FnOnce(&str, CFRange, &str) -> Option<()>,
    ) -> Option<()> {
        let matched = match_suffix(expected, &mut snapshot)?;
        let prepared = matched.prepare(
            expected,
            replacement,
            TextSource::Document,
            EditMethod::Native,
        )?;
        apply_suffix(
            prepared,
            expected,
            replacement,
            snapshot,
            select,
            |snapshot, original, previous, range| {
                if same_range(range, previous) {
                    return Some(());
                }
                confirm_selection(snapshot, original, previous, range)
            },
            write,
        )
    }

    #[test]
    fn typing_remains_live_during_editor_reads_and_joins_the_verified_edit_once() {
        for (before, after) in [
            ("recieve", "receive"),
            ("receive", "recieve"),
            ("keyboad", "keyboard"),
        ] {
            let plan = Plan::<Mac> {
                expected: format!("{before} "),
                erase: before.len() + 1,
                retype: after.into(),
                terminator: Some(Key::Space),
                verify: Some(Language::English),
            };
            let held = Cell::new(false);
            let buffer = RefCell::new(Vec::new());
            let (edit, latest) = freeze_edit(
                || WordEdit::capture(&plan, Language::English, buffer.borrow().clone()),
                |edit| {
                    assert!(!held.get(), "waiting for editor with input held");
                    match edit.buffered.len() {
                        0 => {
                            assert_eq!(edit.expected, plan.expected);
                            buffer.borrow_mut().push(Typed {
                                key: Key::KeyN,
                                shift: true,
                            });
                            None // The editor has already advanced past the first read.
                        }
                        1 => Some("stale offsets"),
                        2 => {
                            assert_eq!(edit.expected, format!("{before} No"));
                            Some("new offsets")
                        }
                        _ => unreachable!(),
                    }
                },
                |expected| {
                    // A second event can arrive while the main queue is busy.
                    if expected.len() == 1 {
                        buffer.borrow_mut().push(Typed {
                            key: Key::KeyO,
                            shift: false,
                        });
                    }
                    if expected != buffer.borrow().as_slice() {
                        return None;
                    }
                    assert!(!held.replace(true));
                    Some(())
                },
            )
            .unwrap();
            assert!(held.get());
            assert_eq!(latest, "new offsets");
            assert_eq!(edit.expected, format!("{before} No"));
            assert_eq!(edit.replacement, format!("{after} No"));
            assert_eq!(edit.buffered.len(), 2);
            let editor = RefCell::new((
                edit.expected.clone(),
                CFRange {
                    location: edit.expected.len() as isize,
                    length: 0,
                },
            ));
            replace_suffix(
                &edit.expected,
                &edit.replacement,
                || Some(editor.borrow().clone()),
                |range, _| {
                    assert!(held.get());
                    editor.borrow_mut().1 = range;
                    Some(range)
                },
                |_, range, inserted| {
                    let mut current = editor.borrow_mut();
                    let start = range.location as usize;
                    let end = start + range.length as usize;
                    assert!(end <= before.len());
                    current.0.replace_range(start..end, inserted);
                    Some(())
                },
            )
            .unwrap();
            let (value, caret) = editor.into_inner();
            assert_eq!(value, edit.replacement);
            assert_eq!(caret.location as usize, value.len());
            assert_eq!(caret.length, 0);
        }
    }

    #[test]
    fn a_pending_space_does_not_hold_input_and_cancellation_never_selects() {
        let plan = Plan::<Mac> {
            expected: "recieve ".into(),
            erase: 8,
            retype: "receive".into(),
            terminator: Some(Key::Space),
            verify: None,
        };
        for cancel in [false, true] {
            let reads = Cell::new(0);
            let held = Cell::new(false);
            let result = freeze_edit(
                || WordEdit::capture(&plan, Language::English, Vec::new()),
                |edit| {
                    match_suffix(&edit.expected, || {
                        assert!(!held.get());
                        reads.set(reads.get() + 1);
                        let value = match reads.get() {
                            1 => "recieve",
                            _ if cancel => return None,
                            2 => "recieve",
                            _ => "recieve ",
                        };
                        Some((
                            value.into(),
                            CFRange {
                                location: value.len() as isize,
                                length: 0,
                            },
                        ))
                    })
                },
                |keys| {
                    assert!(keys.is_empty());
                    assert!(!cancel);
                    assert_eq!(reads.get(), 3);
                    held.set(true);
                    Some(())
                },
            );
            assert_eq!(held.get(), !cancel);
            assert_eq!(result.is_some(), !cancel);
        }
    }

    #[test]
    fn a_shorter_or_retyped_word_requires_fresh_offsets_and_bounded_retries() {
        let plan = Plan::<Mac> {
            expected: "recieve ".into(),
            erase: 8,
            retype: "receive".into(),
            terminator: Some(Key::Space),
            verify: None,
        };
        let typed = |key| Typed { key, shift: false };
        let keys = RefCell::new(vec![typed(Key::KeyN), typed(Key::KeyX)]);
        let capture = || WordEdit::capture(&plan, Language::English, keys.borrow().clone());
        let (edit, prepared) = freeze_edit(
            capture,
            |edit| Some(edit.expected.clone()),
            |observed| match observed {
                [_, last] if last.key == Key::KeyX => {
                    keys.borrow_mut().pop();
                    None
                }
                [_] => {
                    keys.borrow_mut().push(typed(Key::KeyE));
                    None
                }
                _ => Some(()),
            },
        )
        .unwrap();
        assert_eq!(prepared, "recieve ne");
        assert_eq!(edit.replacement, "receive ne");
        let reads = Cell::new(0);
        assert!(freeze_edit(
            capture,
            |_| {
                reads.set(reads.get() + 1);
                let mut keys = keys.borrow_mut();
                if keys.len() == 1 {
                    keys.push(typed(Key::KeyE));
                } else {
                    keys.pop();
                }
                None::<()>
            },
            |_| panic!("froze stale offsets")
        )
        .is_none());
        assert_eq!(reads.get(), crate::types::MAX_WORD_KEYS + 1);
    }

    #[test]
    fn preflight_discards_invalid_reads_and_never_reuses_a_changed_buffer() {
        let plan = Plan::<Mac> {
            expected: "recieve ".into(),
            erase: 8,
            retype: "receive".into(),
            terminator: Some(Key::Space),
            verify: Some(Language::English),
        };
        let key = Cell::new(Key::KeyA);
        let capture = || {
            WordEdit::capture(
                &plan,
                Language::English,
                vec![Typed {
                    key: key.get(),
                    shift: false,
                }],
            )
        };
        let (_, first) = freeze_edit(capture, |_| Some("current"), |_| Some(())).unwrap();
        assert_eq!(first, "current");
        assert!(freeze_edit(
            capture,
            |_| None::<()>,
            |_| panic!("held input for an unavailable editor")
        )
        .is_none());
        assert!(freeze_edit(capture, |_| Some(()), |_| None).is_none());
        assert!(freeze_edit(
            capture,
            |_| Some(()),
            |_| {
                key.set(Key::KeyB);
                None
            }
        )
        .is_none());
        key.set(Key::LeftArrow);
        assert!(capture().is_none());
    }

    #[test]
    fn range_only_editors_use_absolute_offsets_without_reading_the_document() {
        for (expected, replacement, offset, removed, added) in [
            ("recieve Next", "receive Next", 3, 2, "ei"),
            ("receive Next", "recieve Next", 3, 2, "ie"),
            ("🙂akuo ", "🙂שלום ", 2, 4, "שלום"),
            ("keyboad ", "keyboard ", 6, 0, "r"),
            ("keyboad Next", "keyboard Next", 6, 0, "r"),
            ("keyboard Next", "keyboad Next", 6, 1, ""),
            ("תודדה, 🙂", "תודה, 🙂", 3, 1, ""),
            ("keyb Next", "keyboard Next", 4, 0, "oard"),
            ("keyboard ", "keyboad ", 6, 1, ""),
            // The restored caret overlaps the shorter word's edit endpoint.
            ("wordd ", "word ", 4, 2, " "),
        ] {
            let start = 100_000;
            let caret = CFRange {
                location: start + expected.encode_utf16().count() as isize,
                length: 0,
            };
            let source = Cell::new(
                TextSource::suffix(caret, expected, replacement)
                    .unwrap()
                    .with_change(&SuffixChange::between(
                        expected,
                        replacement,
                        EditMethod::Native,
                    )),
            );
            let selection = Cell::new(caret);
            let text = RefCell::new(expected.to_owned());
            replace_suffix(
                expected,
                replacement,
                || {
                    source
                        .get()
                        .read_suffix(selection.get(), |range| {
                            assert_eq!(range.location, start);
                            assert_eq!(range.length, text.borrow().encode_utf16().count() as isize);
                            Ok(CFString::new(&text.borrow()))
                        })
                        .ok()
                },
                |preferred, tail| {
                    let chosen = source.get().edit_range(preferred, tail);
                    selection.set(source.get().absolute(chosen)?);
                    Some(chosen)
                },
                |original, _, inserted| {
                    assert_eq!(original, expected);
                    assert_eq!(selection.get().location, start + offset);
                    assert_eq!(selection.get().length, removed);
                    assert_eq!(inserted, added);
                    let mut units = original.encode_utf16().collect::<Vec<_>>();
                    units.splice(
                        offset as usize..(offset + removed) as usize,
                        inserted.encode_utf16(),
                    );
                    source.set(source.get().writing());
                    text.replace(String::from_utf16(&units).unwrap());
                    selection.set(CFRange {
                        location: start + offset + inserted.encode_utf16().count() as isize,
                        length: 0,
                    });
                    Some(())
                },
            )
            .unwrap();
            assert_eq!(text.into_inner(), replacement);
            assert_eq!(
                selection.get().location,
                start + replacement.encode_utf16().count() as isize
            );
            assert_eq!(selection.get().length, 0);
        }
    }

    #[test]
    fn native_deletions_preserve_rich_neighbors_and_literal_fallback_has_text() {
        for (expected, displayed, after, wanted, removed) in [
            ("wordd ", "wordd\u{a0}", "word ", "word\u{a0}", 1),
            ("cann't", "cann’t", "can't", "can’t", 1),
            ("xשלום", "xשלום", "שלום", "שלום", 1),
            ("keyb🙂", "keyb🙂", "keyb", "keyb", 2),
            ("keyboard", "keyboard", "keyb", "keyb", 4),
        ] {
            let caret = CFRange {
                location: displayed.encode_utf16().count() as isize,
                length: 0,
            };
            let plan = |method| {
                match_suffix(expected, || Some((displayed.to_owned(), caret)))
                    .unwrap()
                    .prepare(expected, after, TextSource::Document, method)
                    .unwrap()
            };
            let native = plan(EditMethod::Native);
            assert_eq!(native.preferred.length, removed);
            assert!(native.inserted.is_empty());
            assert_eq!(native.wanted.0, wanted);
            for method in [EditMethod::TypeInRange, EditMethod::SelectWithArrows] {
                let keys = plan(method);
                assert!(!keys.inserted.is_empty());
                assert!(keys.preferred.length > removed);
                if method == EditMethod::TypeInRange {
                    assert_eq!(keys.wanted.0, wanted);
                    assert!(after[keys.inserted].chars().all(char::is_alphabetic));
                }
                assert!(matches_typed(
                    &keys.wanted.1,
                    &after.encode_utf16().collect::<Vec<_>>()
                ));
            }
        }
    }

    #[test]
    fn literal_deletion_borrows_a_letter_only_when_the_separator_can_stay_put() {
        for (before, after, inserted) in [
            ("wordd ", "word ", " "),
            ("wordd N", "word N", "d"),
            ("wordd! ", "word! ", "d"),
        ] {
            let caret = CFRange {
                location: before.len() as isize,
                length: 0,
            };
            let prepared = match_suffix(before, || Some((before.to_owned(), caret)))
                .unwrap()
                .prepare(
                    before,
                    after,
                    TextSource::suffix(caret, before, after).unwrap(),
                    EditMethod::TypeInRange,
                )
                .unwrap();
            assert_eq!(prepared.preferred.length, 2);
            assert_eq!(&after[prepared.inserted], inserted);
            assert_eq!(prepared.wanted.0, after);
        }
    }

    #[test]
    fn preflight_prepares_the_text_for_the_range_an_editor_can_select() {
        for (expected, replacement, writable, window, inserted) in [
            ("recieve Next", "receive Next", true, false, "ei"),
            ("recieve Next", "receive Next", false, false, "eive Next"),
            ("keyboad ", "keyboard ", true, true, "r"),
            ("keyboad", "keyboard", true, true, "rd"),
            ("keyboad", "keyboard", true, false, "r"),
            ("שלום ", "akuo ", false, true, "akuo "),
        ] {
            let caret = CFRange {
                location: expected.encode_utf16().count() as isize,
                length: 0,
            };
            let source = if window {
                TextSource::suffix(caret, expected, replacement).unwrap()
            } else {
                TextSource::Document
            };
            let matched = match_suffix(expected, || Some((expected.to_owned(), caret))).unwrap();
            let prepared = matched
                .prepare(
                    expected,
                    replacement,
                    source,
                    if writable {
                        EditMethod::Native
                    } else {
                        EditMethod::SelectWithArrows
                    },
                )
                .unwrap();
            assert_eq!(&replacement[prepared.inserted], inserted);
            assert_eq!(prepared.wanted.0, replacement);
            assert_eq!(String::from_utf16(&prepared.wanted.1).unwrap(), replacement);
        }
    }

    #[test]
    fn completion_appends_without_selecting_the_prefix() {
        let editor = RefCell::new((
            "keyb".to_owned(),
            CFRange {
                location: 4,
                length: 0,
            },
        ));
        replace_suffix(
            "keyb",
            "keyboard",
            || Some(editor.borrow().clone()),
            |_, _| panic!("unnecessary selection"),
            |_, range, inserted| {
                assert_eq!((range.location, range.length, inserted), (4, 0, "oard"));
                let mut state = editor.borrow_mut();
                state.0.push_str(inserted);
                state.1.location += inserted.len() as isize;
                Some(())
            },
        )
        .unwrap();
    }

    #[test]
    fn a_longer_replacement_does_not_authorize_a_longer_read_before_writing() {
        let caret = CFRange {
            location: 108,
            length: 0,
        };
        let source = TextSource::suffix(caret, "keyboad ", "keyboard ").unwrap();
        let moved = CFRange {
            location: 109,
            length: 0,
        };
        assert!(source
            .read_suffix(moved, |_| panic!("read beyond the captured word"))
            .is_err());
        assert!(source
            .writing()
            .read_suffix(moved, |range| {
                assert_eq!((range.location, range.length), (100, 9));
                Ok(CFString::new("keyboard "))
            })
            .is_ok());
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
                            (1, "")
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
    fn preflight_never_resumes_after_losing_the_original_anchor() {
        for second in [
            ("two recieve ", 12, 0),
            ("one recieve ", 4, 0),
            ("one recieve ", 11, 1),
            ("one recieve !", 12, 0),
        ] {
            let mut reads = [("one recieve", 11, 0), second, ("one recieve ", 12, 0)].into_iter();
            let result = match_suffix("recieve ", || {
                let (text, location, length) = reads.next()?;
                Some((text.into(), CFRange { location, length }))
            });
            assert!(result.is_none());
            assert_eq!(reads.len(), 1);
        }
        // A space already after the caret can resemble an early AXValue update.
        for settled in ["one recieve next", "one recieve  next"] {
            let mut reads = [("one recieve next", 11), (settled, 12)].into_iter();
            assert!(match_suffix("recieve ", || {
                let (text, location) = reads.next()?;
                Some((
                    text.into(),
                    CFRange {
                        location,
                        length: 0,
                    },
                ))
            })
            .is_some());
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
                            assert_eq!((start, end, inserted), (6, 15, &replacement[3..]));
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
    fn selection_waits_only_while_the_previous_position_is_still_visible() {
        let caret = CFRange {
            location: 8,
            length: 0,
        };
        let requested = CFRange {
            location: 3,
            length: 2,
        };
        let moved = CFRange {
            location: 1,
            length: 0,
        };
        for (first, success, count) in [(caret, true, 2), (moved, false, 1), (requested, true, 1)] {
            let mut reads = 0;
            let result = confirm_selection(
                &mut || {
                    reads += 1;
                    Some((
                        "recieve ".into(),
                        if reads == 1 { first } else { requested },
                    ))
                },
                "recieve ",
                caret,
                requested,
            );
            assert_eq!(result.is_some(), success);
            assert_eq!(reads, count);
        }
    }

    #[test]
    fn host_edit_during_selection_releases_typing_without_waiting_for_old_text() {
        let range = CFRange {
            location: 3,
            length: 2,
        };
        let mut reads = 0;
        assert!(confirm_selection(
            &mut || {
                reads += 1;
                let value = if reads == 1 { "receive " } else { "recieve " };
                Some((value.to_owned(), range))
            },
            "recieve ",
            CFRange {
                location: 8,
                length: 0
            },
            range
        )
        .is_none());
        assert_eq!(reads, 1);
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
    fn postwrite_waits_for_partial_input_but_never_reclaims_a_changed_document() {
        for (first, succeeds) in [
            ("left receve right", true),
            ("left recve right", true),
            ("LEFT receive right", false),
            ("left receive RIGHT", false),
            ("left receive right!", false),
        ] {
            let range = Cell::new(CFRange {
                location: 13,
                length: 0,
            });
            let written = Cell::new(false);
            let reads = Cell::new(0);
            let result = replace_suffix(
                "recieve ",
                "receive ",
                || {
                    let value = if written.get() {
                        reads.set(reads.get() + 1);
                        if reads.get() == 1 {
                            first
                        } else {
                            "left receive right"
                        }
                    } else {
                        "left recieve right"
                    };
                    Some((value.to_string(), range.get()))
                },
                |selection, _| {
                    assert!(succeeds || !written.get(), "moved the host's caret");
                    range.set(selection);
                    Some(selection)
                },
                |_, _, _| {
                    assert!(!written.replace(true));
                    Some(())
                },
            );
            assert_eq!(result.is_some(), succeeds, "{first}");
            assert_eq!(reads.get(), if succeeds { 3 } else { 1 });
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
    fn a_host_selection_after_a_verified_write_is_never_pulled_back() {
        for length in [0, 3] {
            let host = CFRange {
                location: 1,
                length,
            };
            let field = RefCell::new((
                "left recieve Next".to_string(),
                CFRange {
                    location: 17,
                    length: 0,
                },
            ));
            let result = replace_suffix(
                "recieve Next",
                "receive Next",
                || Some(field.borrow().clone()),
                |range, _| {
                    assert_eq!((range.location, range.length), (8, 2));
                    field.borrow_mut().1 = range;
                    Some(range)
                },
                |_, _, _| {
                    *field.borrow_mut() = ("left receive Next".to_string(), host);
                    Some(())
                },
            );
            assert!(result.is_none());
            assert!(same_range(field.borrow().1, host));
        }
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
fn bulk_prewrite_requires_the_original_text_selected_text_and_exact_range() {
    let range = CFRange {
        location: 6,
        length: 2,
    };
    let selection = unsafe {
        CFType::wrap_under_create_rule(AXValueCreate(4, (&range as *const CFRange).cast()))
    };
    let original = "🙂 recieve Next";
    let text = |value| CFString::new(value).as_CFType();
    let read = |items: &[CFType], range| {
        verify_write_snapshot(&CFArray::from_CFTypes(items), original, range, range) == Some(true)
    };
    let good = [text("ie"), text(original), selection.clone()];
    assert!(read(&good, range));
    let caret = CFRange {
        location: 15,
        length: 0,
    };
    let previous = unsafe {
        CFType::wrap_under_create_rule(AXValueCreate(4, (&caret as *const CFRange).cast()))
    };
    let verify = |items: &[CFType]| {
        verify_write_snapshot(&CFArray::from_CFTypes(items), original, caret, range)
    };
    assert_eq!(
        verify(&[text(""), text(original), previous.clone()]),
        Some(false)
    );
    assert_eq!(verify(&good), Some(true));
    assert_eq!(
        verify(&[text("ie"), text(original), previous.clone()]),
        None
    );
    assert_eq!(verify(&[text(""), text("changed"), previous]), None);
    assert!(!read(
        &good,
        CFRange {
            location: 5,
            length: 2
        }
    ));
    assert!(!read(&good[..2], range));
    for invalid in [
        [text("ei"), text(original), selection.clone()],
        [text("ie"), text("🙂 recieve Else"), selection.clone()],
        [text("ie"), text(original), text("6,2")],
        [selection.clone(), text(original), selection.clone()],
        [text("ie"), selection.clone(), selection],
    ] {
        assert!(!read(&invalid, range));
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
