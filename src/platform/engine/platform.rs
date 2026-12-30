//! Capture, focus, and injection contract implemented by each operating system.

use super::{Engine, Injection, Plan, Typed};
use crate::types::Language;
use std::hash::Hash;
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::Duration;

/// Keep explicit accessibility edits and their undo payload bounded.
pub const MAX_SELECTION_BYTES: usize = 64 * 1024;

/// Native selection offsets (UTF-16 on macOS/Windows, Unicode scalars on AT-SPI), plus exact text.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    pub start: isize,
    pub length: isize,
    pub text: String,
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
impl Selection {
    /// AX and UI Automation expose text separately from the native range.
    /// During a retry or readback, reject a moved range before reading it.
    /// Recheck offsets after the provider returns, including any focus query.
    pub(crate) fn read_utf16(
        expected: Option<(isize, isize)>,
        mut range: impl FnMut() -> Option<(isize, isize)>,
        read: impl FnOnce(isize) -> Option<String>,
    ) -> Option<Self> {
        let (start, length) = range()?;
        if start < 0
            || !(1..=MAX_SELECTION_BYTES as isize).contains(&length)
            || start.checked_add(length).is_none()
            || expected.is_some_and(|span| span != (start, length))
        {
            return None;
        }
        let text = read(length)?;
        if text.len() > MAX_SELECTION_BYTES
            || text.contains('\0')
            || text.encode_utf16().count() != length as usize
            || range()? != (start, length)
        {
            return None;
        }
        Some(Self {
            start,
            length,
            text,
        })
    }
}

#[test]
fn selection_reads_require_stable_utf16_offsets() {
    let original = (5, 6);
    let text = |units| {
        assert_eq!(units, 6);
        Some("שלום🙂".to_owned())
    };
    assert_eq!(
        Selection::read_utf16(None, || Some(original), text)
            .unwrap()
            .start,
        5
    );
    for changed in [None, Some((6, 6)), Some((5, 5))] {
        let mut ranges = [Some(original), changed].into_iter();
        assert!(Selection::read_utf16(Some(original), || ranges.next().unwrap(), text).is_none());
    }
    for value in ["שלום", "abcde\0", "abcdefg"] {
        assert!(Selection::read_utf16(None, || Some(original), |_| Some(value.into())).is_none());
    }
}

#[test]
fn selection_read_skips_unrelated_or_invalid_ranges() {
    for (expected, span) in [
        (Some((5, 6)), (6, 6)),
        (Some((5, 6)), (5, 5)),
        (None, (-1, 6)),
        (None, (5, 0)),
        (None, (isize::MAX, 1)),
        (None, (5, MAX_SELECTION_BYTES as isize + 1)),
    ] {
        assert!(
            Selection::read_utf16(expected, || Some(span), |_| panic!("unexpected text read"))
                .is_none()
        );
    }
}

/// A page always includes the original as its last choice.
#[derive(Debug, PartialEq)]
pub struct Preview {
    pub words: Vec<String>,
    pub selected: usize,
    pub page: usize,
    pub pages: usize,
}

impl Preview {
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn matches<P: Platform>(&self, cycle: &super::Cycle<P>) -> bool {
        let (page, offers, selected) =
            Self::page(&cycle.candidates, cycle.index, cycle.resume_index);
        self.page == page
            && self.selected == selected
            && self.words.split_last().is_some_and(|(original, words)| {
                words == offers
                    && *original == super::reading::<P>(&cycle.typed, cycle.original_lang)
            })
    }

    fn page(candidates: &[String], index: usize, resume: usize) -> (usize, &[String], usize) {
        let size = crate::complete::MAX_CANDIDATES;
        // The original belongs to the page we just traversed. Only the next
        // tap should move to the next page, including at wraparound.
        let position = if index < candidates.len() {
            index
        } else {
            resume.checked_sub(1).unwrap_or(candidates.len() - 1)
        };
        let page = position / size;
        let start = page * size;
        let offers = &candidates[start..(start + size).min(candidates.len())];
        (page, offers, (index - start).min(offers.len()))
    }

    pub(super) fn new(
        candidates: &[String],
        original: String,
        index: usize,
        resume: usize,
    ) -> Self {
        let (page, offers, selected) = Self::page(candidates, index, resume);
        let mut words = offers.to_vec();
        words.push(original);
        Self {
            words,
            selected,
            page,
            pages: candidates.len().div_ceil(crate::complete::MAX_CANDIDATES),
        }
    }
}

#[cfg(target_os = "linux")]
use evdev::KeyCode as NativeKey;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use rdev::Key as NativeKey;

/// Keep the physical key in memory. Formatting a profile label belongs to
/// the save worker, outside both the capture callback and the profile lock.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimingKey {
    Physical(NativeKey),
    #[cfg(test)]
    Simulated(char),
}

impl From<NativeKey> for TimingKey {
    fn from(key: NativeKey) -> Self {
        Self::Physical(key)
    }
}

#[cfg(test)]
impl From<char> for TimingKey {
    fn from(key: char) -> Self {
        Self::Simulated(key)
    }
}

impl TimingKey {
    pub(crate) fn label(self) -> String {
        match self {
            Self::Physical(key) => format!("{key:?}"),
            #[cfg(test)]
            Self::Simulated(key) => format!("{key:?}"),
        }
        .to_lowercase()
    }
}

/// Everything the shared state machine needs an OS to answer.
pub trait Platform: Sized + Send + Sync + 'static {
    /// The key type this platform's capture backend produces —
    /// `evdev::KeyCode` or `rdev::Key`.
    type Key: Copy + Eq + Hash + Into<TimingKey> + Send + Sync + std::fmt::Debug + 'static;

    /// What goes on screen in place of what was erased.
    ///
    /// Key positions on Linux (`uinput` speaks keycodes, so a replacement has
    /// to be spelled out as presses) and a finished string on macOS and
    /// Windows. This is the single difference the rest of the module is
    /// generic over.
    type Retype: Send + 'static;

    /// Whatever injection needs a handle to: the `uinput` device on Linux, the
    /// re-entry gate on macOS and Windows.
    type Injector: Send + Sync + 'static;
    type Focus: PartialEq + Send + Sync + 'static;

    /// Stable identity of the focused target, without reading its text.
    /// None where the desktop cannot expose focus; input events still cancel.
    fn focus() -> Option<Self::Focus>;
    /// Recheck a resolved editor. Implementations must still query live focus.
    fn focus_for_replacement(_target: &Self::Focus) -> Option<Self::Focus> {
        Self::focus()
    }
    /// For diagnostics only. A focused window may not expose a text caret.
    fn has_text_focus(_focus: &Self::Focus) -> bool {
        true
    }
    /// Application identity associated with this focus, never the window title.
    fn app_id(focus: &Self::Focus) -> Option<String>;
    fn is_own_focus(_focus: &Self::Focus) -> bool {
        false
    }
    fn current_layout() -> Option<Language> {
        crate::layout::current_layout()
    }
    fn switch_layout_to(lang: Language) -> crate::layout::LayoutSwitch {
        crate::layout::switch_layout_to(lang)
    }
    const REQUIRES_FOCUS: bool = false;
    fn requires_focus() -> bool {
        Self::REQUIRES_FOCUS
    }
    fn input_allowed() -> bool {
        true
    }
    fn input_allowed_in(_focus: Option<&Self::Focus>) -> bool {
        Self::input_allowed()
    }
    /// Fresh native validation, called without the engine lock before editing.
    fn replacement_allowed() -> bool {
        Self::input_allowed()
    }
    fn input_block_reason(_focus: Option<&Self::Focus>) -> &'static str {
        "Secure Input — correction resumes when secure entry ends."
    }
    /// Confirm an empty text field; unavailable context must remain suppressed.
    fn input_empty(_: &Self::Injector) -> bool {
        false
    }

    /// Whether this backend can require an exact native suffix match before editing.
    const VERIFIED_REPLACEMENT: bool = false;

    /// The adapter serializes capture with the edit and rechecks the exact
    /// buffered keys and editor text even when the following word shrinks.
    const RECHECK_BUFFERED_EDITS: bool = false;

    /// Selected text is read only on an explicit gesture, never during typing.
    fn selection(_focus: &Self::Focus) -> Option<Selection> {
        None
    }
    /// Replace only if the same selection still exists. Return its new range.
    fn replace_selection(
        _engine: &Engine<Self>,
        _focus: &Self::Focus,
        _expected: &Selection,
        _text: &str,
        _generation: u64,
    ) -> Option<Selection> {
        None
    }

    /// Only backends with a safe caret-anchored, nonactivating presenter opt in.
    const PREVIEW_ALTERNATIVES: bool = false;
    fn preview_alternatives() -> bool {
        Self::PREVIEW_ALTERNATIVES
    }
    fn show_preview(
        _engine: Arc<Engine<Self>>,
        _generation: u64,
        _choices: Preview,
        _reuse_anchor: bool,
    ) {
    }
    fn hide_preview() {}

    // ── the keys the state machine names ────────────────────────────────────

    const SHIFT_LEFT: Self::Key;
    const SHIFT_RIGHT: Self::Key;
    const CTRL_LEFT: Self::Key;
    const CTRL_RIGHT: Self::Key;
    const CAPS_LOCK: Self::Key;
    const BACKSPACE: Self::Key;

    /// Space or Enter — the keys that finish a word. Enter is never replayed.
    fn is_terminator(key: Self::Key) -> bool;

    /// Enter ends phrase context even when a correction is still pending.
    fn is_line_break(key: Self::Key) -> bool;

    /// Cursor and focus keys, and (on Linux, where they arrive as keys) mouse
    /// buttons. They end the current word without checking it, so a stale
    /// buffer cannot leak into the next one.
    fn is_reset(key: Self::Key) -> bool;

    /// Mouse buttons may arrive on a keyboard event stream, as on Linux.
    /// A click starts fresh capture instead of marking the next word incomplete.
    fn is_mouse_button(_key: Self::Key) -> bool {
        false
    }

    /// Whether this key is a modifier: shift, control, alt, super, caps lock.
    ///
    /// Used for one thing — spotting the *shape* of a keyboard-layout hotkey, so
    /// the cached layout can be dropped before it goes stale (see
    /// [`crate::layout::invalidate`]). Every combination anyone binds to a
    /// layout switch is either two modifiers or a modifier and space, and
    /// naming the modifiers is the whole of what the engine needs to recognise
    /// that.
    fn is_modifier(key: Self::Key) -> bool;

    // ── characters ──────────────────────────────────────────────────────────

    /// The English character this key types with `shift` in the state it was
    /// typed in. Letters come back **lowercase** whatever the shift — the
    /// dictionaries are lowercase and the capitalization is tracked separately
    /// — but a symbol key gives its shifted form, or `!` reads as `1`.
    fn english_char(key: Self::Key, shift: bool) -> Option<char>;

    /// The English character this key types with no shift at all. Only used to
    /// decide whether a key belongs in the word buffer.
    fn english_char_plain(key: Self::Key) -> Option<char>;

    /// The Hebrew character this key types. Hebrew has no case, and shift there
    /// types punctuation, so there is no shifted variant.
    fn hebrew_char(key: Self::Key) -> Option<char>;

    // ── building a replacement ──────────────────────────────────────────────

    /// Reproduce exactly what the user typed, as something injectable.
    ///
    /// Linux replays their own key presses, which is what makes an
    /// irreproducible capitalisation (`sHiFtY`) survive; `lang` gates the
    /// shifts, because a Hebrew target has no capitals and shift there types
    /// punctuation. macOS and Windows build the string [`super::reading`] gives.
    fn retype_original(keys: &[Typed<Self::Key>], lang: Language) -> Self::Retype;

    /// Arbitrary text — a spelling correction, an expansion, a completion.
    /// `None` when this platform cannot type some character of it, which is a
    /// reason to drop the fix rather than inject half a word.
    fn retype_text(text: &str) -> Option<Self::Retype>;

    /// Encode the planned replacement in the supplied layout, including
    /// Hebrew on keycode injectors.
    fn retype_completion(text: &str, _lang: Language) -> Option<Self::Retype> {
        Self::retype_text(text)
    }

    /// How many characters this will put on screen. Every key produces exactly
    /// one character, which is what lets an erase count be a key count.
    fn retype_len(retype: &Self::Retype) -> usize;

    /// Join injectable payloads without losing the original separator keys.
    fn append_retype(retype: &mut Self::Retype, tail: Self::Retype);

    /// Append literal text to a payload that requires a verified native edit.
    fn append_verified_text(retype: &mut Self::Retype, text: &str) -> Option<()> {
        Self::append_retype(retype, Self::retype_text(text)?);
        Some(())
    }

    /// The word buffer to leave behind once this is on screen: the last word of
    /// it, since an abbreviation expansion may carry spaces and only the tail
    /// is still in progress.
    fn buffer_after(retype: &Self::Retype, lang: Language) -> Vec<Typed<Self::Key>>;

    // ── injection ───────────────────────────────────────────────────────────

    /// Finish keycode release checks before changing the desktop layout.
    /// Text injectors need no physical release wait.
    fn prepare_injection(
        _engine: &Engine<Self>,
        _plan: &Plan<Self>,
        _generation: u64,
        _target_layout: Option<Language>,
    ) -> bool {
        true
    }

    /// Put the replacement on screen: wait for whatever has to be released,
    /// erase `plan.erase` characters, type the replacement, press the
    /// terminator if there is one, and replay any keys the user got in
    /// meanwhile.
    ///
    /// Report the preserved keys and whether the editor confirmed delivery.
    fn inject(
        engine: &Engine<Self>,
        plan: Plan<Self>,
        generation: u64,
    ) -> Option<Injection<Self::Key>>;

    /// May be called from capture. Queue display work without blocking or
    /// reading editor state on the calling thread.
    fn show_feedback(_focus: &Self::Focus, _feedback: super::Feedback) {}
    fn fade_feedback() {}

    /// A native reader is still dispatching a fetched batch of physical input.
    fn capture_pending(_injector: &Self::Injector) -> bool {
        false
    }

    /// False only when the backend can prove no destructive edit has begun.
    /// This permits restoring a layout changed for an abandoned replacement.
    fn injection_started(_injector: &Self::Injector) -> bool {
        true
    }

    /// The injection lifecycle flag, when this platform has one. Native capture
    /// backends distinguish our injected events from physical input themselves;
    /// Linux filters by device name and has no flag here.
    fn injecting_flag(injector: &Self::Injector) -> Option<&std::sync::atomic::AtomicBool>;

    /// Release deferred native input.
    fn injection_finished() {}

    /// Let replayed typing update the caret context before running queued actions.
    fn input_replay_pending(_injector: &Self::Injector) -> bool {
        false
    }

    // ── platform safety differences ────────────────────────────────────────

    /// Only safe when injected events explicitly ignore physical Ctrl flags.
    /// Other platforms still cancel rather than risk injecting Ctrl+Backspace.
    const QUEUE_UNDO_DURING_REPLACEMENT: bool = false;

    /// Maximum separation between two evdev reports of the same press.
    ///
    /// `Some` on Linux only, where one press arrives on several evdev nodes.
    /// macOS and Windows have a single event stream and need no such guard —
    /// applying one there would swallow genuine auto-repeat.
    #[cfg(target_os = "linux")]
    const DEDUP_WINDOW: Option<Duration> = None;

    /// Whether a refused layout switch abandons an undo.
    ///
    /// True on Linux: `uinput` speaks keycodes, so what a replayed key spells
    /// depends on the layout being live when it lands, and replaying into the
    /// old layout would just re-enter the correction. False on macOS and
    /// Windows, which put the restored text back as *text* — layout-independent
    /// — and switch only so the user's next keystroke is in the right language.
    const ABORT_UNDO_IF_LAYOUT_REFUSED: bool = false;
}
