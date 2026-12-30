//! Clipboard-free selection rescue for native Edit and RichEdit controls.
use super::engine::{Engine, Platform, Selection, MAX_SELECTION_BYTES};
use super::windows::Windows;
use winapi::um::winuser::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationTextPattern, UIA_TextPatternId,
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

// A failed class query cannot authorize either capture or keyboard replay.
// Keep this on the stack: it runs for every physical key in the hook.
fn native_edit(focus: usize) -> Option<bool> {
    let mut class = [0u16; 256];
    let count = unsafe { GetClassNameW(focus as _, class.as_mut_ptr(), class.len() as i32) };
    if count <= 0 || count as usize >= class.len() - 1 {
        return None;
    }
    let class = &class[..count as usize];
    let is = |name: &[u8]| {
        class.len() == name.len()
            && class
                .iter()
                .zip(name)
                .all(|(&unit, &letter)| unit <= 127 && (unit as u8).eq_ignore_ascii_case(&letter))
    };
    Some(is(b"edit") || is(b"richedit20w") || is(b"richedit50w"))
}

fn editable_style(focus: usize) -> bool {
    unsafe {
        let style = GetWindowLongW(focus as _, GWL_STYLE) as u32;
        style != 0 && style & (ES_PASSWORD | ES_READONLY) == 0 && IsWindowEnabled(focus as _) != 0
    }
}

fn writable(focus: usize) -> bool {
    native_edit(focus) == Some(true) && editable_style(focus)
}

/// Native controls expose protection flags without a blocking accessibility query.
pub(super) fn input_allowed(focus: usize) -> bool {
    native_edit(focus).is_some_and(|native| !native || editable_style(focus))
}

/// A failed native match must never fall through to counted Backspaces.
pub(super) fn keyboard_fallback_allowed(focus: usize) -> bool {
    native_edit(focus) == Some(false)
}

fn message(focus: usize, message: u32, wparam: usize, lparam: isize) -> Option<usize> {
    let mut result = 0;
    (unsafe {
        SendMessageTimeoutW(
            focus as _,
            message,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            100,
            &mut result,
        )
    } != 0)
        .then_some(result)
}

fn selection_offsets(focus: usize) -> Option<(u32, u32)> {
    let (mut start, mut end) = (0u32, 0u32);
    message(
        focus,
        EM_GETSEL as u32,
        &mut start as *mut u32 as usize,
        &mut end as *mut u32 as isize,
    )?;
    Some((start, end))
}

fn suffix_start(text: &[u16], caret: usize, expected: &[u16]) -> Option<usize> {
    let prefix = text.get(..caret)?;
    // RichEdit may expose different newline widths in WM_GETTEXT and EM_GETSEL.
    if caret != text.len() && text.iter().any(|unit| matches!(unit, 10 | 13)) {
        return None;
    }
    prefix.ends_with(expected).then(|| caret - expected.len())
}

fn edit_text(focus: usize) -> Option<Vec<u16>> {
    let length = message(focus, WM_GETTEXTLENGTH, 0, 0)?;
    if length == 0 || length > MAX_SELECTION_BYTES {
        return None;
    }
    let mut text = vec![0u16; length + 1];
    let copied = message(focus, WM_GETTEXT, length + 1, text.as_mut_ptr() as isize)?;
    if copied > length || message(focus, WM_GETTEXTLENGTH, 0, 0)? != length {
        return None;
    }
    text.truncate(copied);
    Some(text)
}

/// Recheck the same native edit and caret before displaying an undo preview.
pub(super) fn undo_matches(focus: usize, start: isize, expected: &str) -> bool {
    let expected: Vec<_> = expected.encode_utf16().collect();
    let Ok(start) = usize::try_from(start) else {
        return false;
    };
    let Some(end) = start
        .checked_add(expected.len())
        .and_then(|n| u32::try_from(n).ok())
    else {
        return false;
    };
    writable(focus)
        && selection_offsets(focus) == Some((end, end))
        && edit_text(focus)
            .is_some_and(|text| suffix_start(&text, end as usize, &expected) == Some(start))
        && selection_offsets(focus) == Some((end, end))
}

// A known, single-line Unicode value needs no size probe before WM_GETTEXT.
// Leave room for one unexpected unit plus the terminator so even a longer
// field with an identical prefix cannot look like an exact match. Recheck
// length after the read in case the control changed while replying.
fn matches_edit_text(focus: usize, expected: &[u16], scratch: &mut [u16]) -> bool {
    if scratch.is_empty() {
        return edit_text(focus).as_deref() == Some(expected);
    }
    let Some(buffer) = scratch.get_mut(..expected.len() + 2) else {
        return false;
    };
    message(
        focus,
        WM_GETTEXT,
        buffer.len(),
        buffer.as_mut_ptr() as isize,
    ) == Some(expected.len())
        && &buffer[..expected.len()] == expected
        && message(focus, WM_GETTEXTLENGTH, 0, 0) == Some(expected.len())
}

fn space_inserted(before: &[u16], after: &[u16], caret: usize) -> bool {
    let Some((left, right)) = before.split_at_checked(caret) else {
        return false;
    };
    after.get(..caret) == Some(left)
        && after.get(caret) == Some(&u16::from(b' '))
        && after.get(caret + 1..) == Some(right)
}

fn wait_for_trigger_space(
    focus: usize,
    caret: usize,
    text: &[u16],
    valid: &impl Fn() -> bool,
) -> Option<Vec<u16>> {
    use std::time::{Duration, Instant};
    let started = Instant::now();
    while valid() && writable(focus) {
        let (start, end) = selection_offsets(focus)?;
        if start != end {
            return None;
        }
        let position = start as usize;
        let updated = edit_text(focus)?;
        if position == caret + 1 && space_inserted(text, &updated, caret) {
            return Some(updated);
        }
        if position != caret
            || updated != text
            || !crate::timing::pause_for_poll(
                started,
                crate::timing::TRIGGER_SPACE_WAIT,
                Duration::from_millis(1),
            )
        {
            return None;
        }
    }
    None
}

/// Replace the exact `expected` suffix standing immediately before the
/// caret, preserving everything before and after it.
///
/// Alignment is only trusted where `EM_GETSEL` and `WM_GETTEXT` necessarily
/// agree (single-line text or the caret at the end), so anything ambiguous
/// (a selection, multi-line offset drift, unreadable text) fails closed and
/// changes nothing. Edit and RichEdit controls only.
pub(super) fn replace_expected_suffix(
    focus: usize,
    expected: &str,
    replacement: &str,
    valid: impl Fn() -> bool,
    start_edit: impl FnOnce(),
) -> Option<isize> {
    let units: Vec<u16> = expected.encode_utf16().collect();
    let replacement_wide: Vec<u16> = replacement.encode_utf16().chain(Some(0)).collect();
    if units.is_empty()
        || replacement.is_empty()
        || replacement.contains('\0')
        || replacement_wide.len() > MAX_SELECTION_BYTES
    {
        return None;
    }
    if !writable(focus) || !valid() {
        return None;
    }
    let (start, end) = selection_offsets(focus)?;
    if start != end {
        // A selection is not ours to collapse.
        return None;
    }
    let mut caret = start as usize;
    let mut text = edit_text(focus)?;
    let begin = if let Some(begin) = suffix_start(&text, caret, &units) {
        begin
    } else {
        let (&last, word) = units.split_last()?;
        if last != u16::from(b' ') || word.is_empty() {
            return None;
        }
        let begin = suffix_start(&text, caret, word)?;
        text = wait_for_trigger_space(focus, caret, &text, &valid)?;
        caret += 1;
        begin
    };
    let replacement_len = replacement_wide.len() - 1;
    let new_caret = begin + replacement_len;
    if text.len() - units.len() + replacement_len > MAX_SELECTION_BYTES {
        return None;
    }
    let unicode = unsafe { IsWindowUnicode(focus as _) } != 0;
    if caret < text.len() && !unicode {
        return None;
    }
    // End the edit at the caret so the control puts it back in one operation.
    // Keep validating the entire document, including the untouched prefix.
    let skip = if unicode {
        super::shared_prefix(expected, replacement)
            .encode_utf16()
            .count()
    } else {
        0
    };
    let word_start = begin as isize;
    let begin = begin + skip;
    // Prepare both comparisons before exposing a selection. Keep ANSI and
    // multiline controls on the general reader due to newline/size conversion.
    let mut expected_text = Vec::with_capacity(new_caret + text.len() - caret);
    expected_text.extend_from_slice(&text[..begin]);
    expected_text.extend_from_slice(&replacement_wide[skip..replacement_len]);
    expected_text.extend_from_slice(&text[caret..]);
    let mut scratch = if unicode
        && !text
            .iter()
            .chain(&replacement_wide)
            .any(|u| matches!(u, 10 | 13))
    {
        vec![0; text.len().max(expected_text.len()) + 2]
    } else {
        Vec::new()
    };
    // A control can block while answering EM_GETSEL. Check cancellation
    // after each reply, as close as possible to the next mutation.
    if selection_offsets(focus)? != (caret as u32, caret as u32) || !valid() {
        return None;
    }
    start_edit();
    if begin != caret {
        message(focus, EM_SETSEL as u32, begin, caret as isize)?;
    }
    let text_matches = writable(focus) && matches_edit_text(focus, &text, &mut scratch);
    let (selected_start, selected_end) = selection_offsets(focus)?;
    if !text_matches
        || !valid()
        || Windows::focus() != Some(focus)
        || selected_start as usize != begin
        || selected_end as usize != caret
    {
        if begin != caret
            && selected_start as usize == begin
            && selected_end as usize == caret
            && selection_offsets(focus) == Some((selected_start, selected_end))
            && Windows::focus() == Some(focus)
        {
            message(focus, EM_SETSEL as u32, caret, caret as isize)?;
        }
        return None;
    }
    message(
        focus,
        EM_REPLACESEL as u32,
        1,
        replacement_wide[skip..].as_ptr() as isize,
    )?;
    // The control can normalize the replacement while leaving the caret at
    // the expected offset. Verify the text before recording a successful edit.
    (Windows::focus() == Some(focus)
        && writable(focus)
        && matches_edit_text(focus, &expected_text, &mut scratch)
        && selection_offsets(focus)? == (new_caret as u32, new_caret as u32)
        && valid())
    .then_some(word_start)
}

fn text_pattern(focus: usize) -> Option<(Apartment, IUIAutomationTextPattern)> {
    if Windows::focus() != Some(focus) || !writable(focus) {
        return None;
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let apartment = Apartment;
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        automation.SetConnectionTimeout(100).ok()?;
        automation.SetTransactionTimeout(100).ok()?;
        let element = automation
            .ElementFromHandle(windows::Win32::Foundation::HWND(focus as _))
            .ok()?;
        if element.CurrentIsPassword().ok()?.as_bool() {
            return None;
        }
        let pattern: IUIAutomationTextPattern =
            element.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
        Some((apartment, pattern))
    }
}

pub(super) fn selection(focus: usize) -> Option<Selection> {
    read_selection(focus, None)
}

fn read_selection(focus: usize, expected: Option<(isize, isize)>) -> Option<Selection> {
    let (_apartment, pattern) = text_pattern(focus)?;
    Selection::read_utf16(
        expected,
        || {
            let (start, end) = selection_offsets(focus)?;
            Some((
                isize::try_from(start).ok()?,
                isize::try_from(end.checked_sub(start)?).ok()?,
            ))
        },
        |length| unsafe {
            let selections = pattern.GetSelection().ok()?;
            if selections.Length().ok()? != 1 {
                return None;
            }
            // One extra character catches a longer selection even when
            // its prefix is identical. The native range is bounded above.
            let native_text = selections
                .GetElement(0)
                .ok()?
                .GetText(length as i32 + 1)
                .ok()?;
            if Windows::focus() != Some(focus) || !writable(focus) {
                return None;
            }
            String::try_from(&native_text).ok()
        },
    )
}

pub(super) fn replace(
    engine: &Engine<Windows>,
    focus: usize,
    expected: &Selection,
    text: &str,
    generation: u64,
) -> Option<Selection> {
    replace_verified(
        focus,
        expected,
        text,
        || engine.replacement_valid_for(generation, &focus),
        || engine.selection_current(generation, &focus),
    )
}

fn replace_verified(
    focus: usize,
    expected: &Selection,
    text: &str,
    valid: impl Fn() -> bool,
    current: impl FnOnce() -> bool,
) -> Option<Selection> {
    if text.is_empty() || text.len() > MAX_SELECTION_BYTES || text.contains('\0') {
        return None;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let end = expected.start.checked_add(wide.len() as isize - 1)?;
    // Read both the range and its text after the blocking focus query.
    if !valid()
        || read_selection(focus, Some((expected.start, expected.length))).as_ref() != Some(expected)
        || !current()
    {
        return None;
    }
    // These system messages are marshalled across processes; custom WM_USER messages are not.
    message(focus, EM_REPLACESEL as u32, 1, wide.as_ptr() as isize)?;
    // EM_REPLACESEL collapses the selection at the end of the inserted text.
    // Never take a different caret or selection back from the user.
    if Windows::focus() != Some(focus)
        || !valid()
        || !writable(focus)
        || selection_offsets(focus)? != (end as u32, end as u32)
    {
        return None;
    }
    message(focus, EM_SETSEL as u32, expected.start as usize, end)?;
    let after = read_selection(focus, Some((expected.start, end - expected.start)))?;
    (after.text == text).then_some(after)
}

/// A UIA character can span multiple UTF-16 units. Check the resolved text
/// before trusting the rectangle, including for bidi and rich text editors.
pub(super) fn word_bounds(focus: usize, start: i32, word: &str) -> Option<[f64; 4]> {
    use windows::Win32::System::Ole::*;
    use windows::Win32::UI::Accessibility::{
        TextPatternRangeEndpoint_End as END, TextPatternRangeEndpoint_Start as START,
        TextUnit_Character as CHARACTER,
    };
    let (_apartment, pattern) = text_pattern(focus)?;
    unsafe {
        let range = pattern.DocumentRange().ok()?;
        let length = word.chars().count() as i32;
        if range.MoveEndpointByUnit(START, CHARACTER, start).ok()? != start {
            return None;
        }
        range.MoveEndpointByRange(END, &range, START).ok()?;
        if range.MoveEndpointByUnit(END, CHARACTER, length).ok()? != length
            || range
                .GetText(word.encode_utf16().count() as i32 + 1)
                .ok()?
                .iter()
                .copied()
                .ne(word.encode_utf16())
        {
            return None;
        }
        let array = range.GetBoundingRectangles().ok()?;
        if array.is_null() {
            return None;
        }
        let read = || {
            // One rectangle only. Never tint the gap between wrapped lines.
            if SafeArrayGetDim(array) != 1
                || SafeArrayGetElemsize(array) != 8
                || SafeArrayGetLBound(array, 1).ok()? != 0
                || SafeArrayGetUBound(array, 1).ok()? != 3
            {
                return None;
            }
            let mut rect = [0f64; 4];
            for (i, value) in rect.iter_mut().enumerate() {
                SafeArrayGetElement(array, &(i as i32), (value as *mut f64).cast()).ok()?;
            }
            Some(rect)
        };
        let result = read();
        let _ = SafeArrayDestroy(array);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn exact_suffix_handles_utf16_carets_and_rejects_multiline_offset_drift() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let text = wide("🙂 שלום right");
        let caret = wide("🙂 שלום").len();
        assert_eq!(suffix_start(&text, caret, &wide("שלום")), Some(3));
        assert_eq!(suffix_start(&text, caret - 1, &wide("שלום")), None);
        assert_eq!(suffix_start(&text, text.len() + 1, &wide("right")), None);
        let lines = wide("left\r\nשלום right");
        assert_eq!(suffix_start(&lines, 10, &wide("שלום")), None);
        assert_eq!(suffix_start(&lines, lines.len(), &wide("right")), Some(11));
    }

    #[test]
    fn trigger_space_must_be_the_only_change_at_the_original_caret() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let before = wide("🙂 recieve right");
        let caret = wide("🙂 recieve").len();
        assert!(space_inserted(&before, &wide("🙂 recieve  right"), caret));
        for changed in [
            "🙂 recieve right",
            "🙂 receivex right",
            "🙂 receive  right",
            "🙂 recieve  next",
        ] {
            assert!(!space_inserted(&before, &wide(changed), caret), "{changed}");
        }
    }

    #[test]
    fn unicode_readback_rejects_growth_truncation_and_same_length_changes() {
        unsafe {
            let class: Vec<_> = "EDIT\0".encode_utf16().collect();
            let text: Vec<_> = "🙂 recieve Next\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                text.as_ptr(),
                WS_POPUP,
                0,
                0,
                100,
                100,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                winapi::um::libloaderapi::GetModuleHandleW(std::ptr::null()),
                std::ptr::null_mut(),
            );
            assert!(!hwnd.is_null());
            let mut scratch = [0; 32];
            for (value, matches) in [
                ("🙂 recieve Next", true),
                ("🙂 recieve Nex", false),
                ("🙂 recieve Next!", false),
                ("🙂 receive Next", false),
            ] {
                let expected: Vec<_> = value.encode_utf16().collect();
                assert_eq!(
                    matches_edit_text(hwnd as usize, &expected, &mut scratch),
                    matches
                );
            }
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn missing_control_never_authorizes_capture_or_fallback() {
        assert!(!input_allowed(0));
        assert!(!keyboard_fallback_allowed(0));
    }

    #[test]
    fn native_fields_block_password_capture_and_failed_match_fallback() {
        unsafe {
            let class: Vec<_> = "EDIT\0".encode_utf16().collect();
            for (style, enabled, allowed) in [
                (0, true, true),
                (ES_PASSWORD, true, false),
                (ES_READONLY, true, false),
                (0, false, false),
            ] {
                let hwnd = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP | style,
                    0,
                    0,
                    100,
                    100,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    winapi::um::libloaderapi::GetModuleHandleW(std::ptr::null()),
                    std::ptr::null_mut(),
                );
                assert!(!hwnd.is_null());
                EnableWindow(hwnd, i32::from(enabled));
                let focus = hwnd as usize;
                let capture = input_allowed(focus);
                let fallback = keyboard_fallback_allowed(focus);
                let mut began = false;
                assert!(replace_expected_suffix(
                    focus,
                    "stale ",
                    "replacement ",
                    || true,
                    || began = true
                )
                .is_none());
                DestroyWindow(hwnd);
                assert_eq!(capture, allowed, "style {style}, enabled {enabled}");
                assert!(
                    !fallback,
                    "rejected native matches must not emit Backspaces"
                );
                assert!(!began, "a pre-edit refusal must permit layout restoration");
            }
        }
    }

    #[test]
    #[ignore = "opens a disposable native Windows Edit control and takes focus"]
    fn native_selection_round_trip() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use winapi::shared::minwindef::{LPARAM, LRESULT, UINT, WPARAM};
        use winapi::shared::windef::HWND;
        use winapi::um::commctrl::{DefSubclassProc, SetWindowSubclass};

        static NORMALIZE_NEXT: AtomicBool = AtomicBool::new(false);
        unsafe extern "system" fn normalize(
            hwnd: HWND,
            message: UINT,
            wparam: WPARAM,
            lparam: LPARAM,
            _: usize,
            _: usize,
        ) -> LRESULT {
            if message == EM_REPLACESEL as u32 && NORMALIZE_NEXT.swap(false, Ordering::Relaxed) {
                let wide: Vec<_> = "FIXD\0".encode_utf16().collect();
                return DefSubclassProc(hwnd, message, wparam, wide.as_ptr() as isize);
            }
            DefSubclassProc(hwnd, message, wparam, lparam)
        }

        let (send, receive) = std::sync::mpsc::channel();
        let ui = std::thread::spawn(move || unsafe {
            let class: Vec<u16> = "EDIT\0".encode_utf16().collect();
            let initial: Vec<u16> = "left akuo right\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                initial.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE | ES_MULTILINE,
                100,
                100,
                600,
                300,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                winapi::um::libloaderapi::GetModuleHandleW(std::ptr::null()),
                std::ptr::null_mut(),
            );
            assert!(!hwnd.is_null());
            assert_ne!(SetWindowSubclass(hwnd, Some(normalize), 1, 0), 0);
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
            SendMessageW(hwnd, EM_SETSEL as u32, 5, 9);
            send.send(hwnd as usize).unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut event = std::mem::zeroed();
            while IsWindow(hwnd) != 0 && Instant::now() < deadline {
                while PeekMessageW(&mut event, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&event);
                    DispatchMessageW(&event);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if IsWindow(hwnd) != 0 {
                DestroyWindow(hwnd);
            }
        });
        let focus = receive.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(
            !keyboard_fallback_allowed(focus),
            "a native selection must not be erased by fallback"
        );
        message(focus, EM_SETSEL as u32, 9, 9).unwrap();
        for (expected, replacement) in [("akuo", "שלום🙂"), ("שלום🙂", "akuo")] {
            replace_expected_suffix(focus, expected, replacement, || true, || {}).unwrap();
        }
        let set_text = |value: &str| {
            let wide: Vec<_> = value.encode_utf16().chain(Some(0)).collect();
            message(focus, WM_SETTEXT, 0, wide.as_ptr() as isize).unwrap();
        };
        for (before, after) in [
            ("keyb", "keyboard"),
            ("keyboard", "keyb"),
            ("🙂recieve Next", "🙂receive Next"),
        ] {
            set_text(&format!("left {before} right"));
            let caret = 5 + before.encode_utf16().count();
            message(focus, EM_SETSEL as u32, caret, caret as isize).unwrap();
            let start = replace_expected_suffix(focus, before, after, || true, || {}).unwrap();
            assert_eq!(start, 5, "feedback starts before the shared prefix");
            assert_eq!(
                String::from_utf16(&edit_text(focus).unwrap()).unwrap(),
                format!("left {after} right")
            );
            let end = 5 + after.encode_utf16().count() as u32;
            assert_eq!(selection_offsets(focus), Some((end, end)));
        }
        set_text("left akuo right");
        message(focus, EM_SETSEL as u32, 9, 9).unwrap();
        NORMALIZE_NEXT.store(true, Ordering::Relaxed);
        assert!(replace_expected_suffix(focus, "akuo", "fixd", || true, || {}).is_none());
        assert_eq!(selection_offsets(focus), Some((9, 9)));
        assert_eq!(
            String::from_utf16(&edit_text(focus).unwrap()).unwrap(),
            "left FIXD right"
        );
        set_text("left akuo right");
        message(focus, EM_SETSEL as u32, 9, 9).unwrap();
        assert!(replace_expected_suffix(
            focus,
            "akuo",
            "שלום",
            || true,
            || set_text("left acuo right"),
        )
        .is_none());
        assert_eq!(
            String::from_utf16(&edit_text(focus).unwrap()).unwrap(),
            "left acuo right"
        );
        set_text("left akuo right");
        message(focus, EM_SETSEL as u32, 5, 9).unwrap();
        let before = selection(focus)
            .expect("native Edit must expose its selected text; keep this test in foreground");
        assert_eq!(before.text, "akuo");
        assert!(replace_verified(
            focus,
            &before,
            "שלום",
            || {
                set_text("left acuo right");
                message(focus, EM_SETSEL as u32, 5, 9).unwrap();
                true
            },
            || true
        )
        .is_none());
        assert_eq!(selection(focus).unwrap().text, "acuo");
        set_text("left akuo right");
        message(focus, EM_SETSEL as u32, 5, 9).unwrap();
        assert!(replace_verified(focus, &before, "שלום", || true, || false).is_none());
        assert!(replace_verified(focus, &before, "שלום", || false, || true).is_none());
        assert_eq!(selection(focus).as_ref(), Some(&before));
        for move_after_write in [false, true] {
            let validated = std::cell::Cell::new(false);
            assert!(replace_verified(
                focus,
                &before,
                "שלום",
                || {
                    if validated.replace(true) == move_after_write {
                        message(focus, EM_SETSEL as u32, 0, 4).unwrap();
                    }
                    true
                },
                || true
            )
            .is_none());
            assert_eq!(selection_offsets(focus), Some((0, 4)));
            assert_eq!(
                String::from_utf16(&edit_text(focus).unwrap()).unwrap(),
                if move_after_write {
                    "left שלום right"
                } else {
                    "left akuo right"
                }
            );
            set_text("left akuo right");
            message(focus, EM_SETSEL as u32, 5, 9).unwrap();
        }
        let after =
            replace_verified(focus, &before, "שלום", || true, || true).expect("native replacement");
        assert!(replace_verified(focus, &before, "stale", || true, || true).is_none());
        assert_eq!(
            replace_verified(focus, &after, &before.text, || true, || true).as_ref(),
            Some(&before)
        );
        unsafe {
            let mut text = [0u16; 64];
            let count = GetWindowTextW(focus as _, text.as_mut_ptr(), text.len() as i32);
            assert_eq!(
                String::from_utf16(&text[..count as usize]).unwrap(),
                "left akuo right"
            );
            SendMessageW(focus as _, EM_SETREADONLY as u32, 1, 0);
        }
        assert!(selection(focus).is_none());
        assert!(!keyboard_fallback_allowed(focus));
        unsafe {
            PostMessageW(focus as _, WM_CLOSE, 0, 0);
        }
        ui.join().unwrap();
    }
}
