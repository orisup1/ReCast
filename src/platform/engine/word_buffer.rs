//! Tracked words, undo state, and text-context invalidation.

use super::{Platform, Selection};
use crate::dictionary::History;
use crate::types::{Language, Replaceable, WordBuffer};
#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::collections::{HashSet, VecDeque};
#[cfg(any(target_os = "linux", test))]
use std::time::Duration;
use std::time::SystemTime;

/// Keep correction undo bounded while the cursor advances through spaces.
pub(super) const MAX_UNDO_SPACES: usize = 32;

/// Keep a correction undoable while the user types into the next word,
/// bounded so the erase/restore math stays small. Everything typed after a
/// correction — letters and spaces both — is recorded here; past the limit
/// the correction can no longer be undone.
pub(super) const MAX_UNDO_SUFFIX: usize = MAX_UNDO_SPACES;
pub(super) const MAX_SUGGESTION_REQUESTS: usize = 32;

/// One key of the word being typed, with the shift state it was typed under.
/// The buffer holds key *positions*, which carry no case of their own, so the
/// shift has to be recorded here or the capitalization is lost by the time a
/// correction is typed back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Typed<K> {
    pub key: K,
    pub shift: bool,
}

/// Short words plus their separator fit inline. Longer snapshots keep the
/// existing limits and spill to the heap without truncation.
pub(super) type KeySnapshot<K> = smallvec::SmallVec<[Typed<K>; 16]>;

/// Tracked text available to the conversion and optional undo gestures.
/// Corrections carry both visible keys and undo data; skipped words can be
/// converted by double-tap action. Cursor movement invalidates every variant.
pub enum LastAction<P: Platform> {
    /// A correction landed and the cursor is still on it.
    Fixed(LastFix<P>),
    Selection {
        before: String,
        after: Selection,
    },
    /// A word was passed over only because it is on one of the user's lists.
    Skipped(LastSkip<P>),
    /// An unchanged word can be explicitly reconsidered, including ambiguous words.
    Unchanged {
        keys: KeySnapshot<P::Key>,
        terminator: Option<P::Key>,
        trailing_spaces: Vec<Typed<P::Key>>,
        layout: Option<Language>,
    },
}

/// A correction that is on screen right now, with the cursor still sitting
/// immediately after it, with both visible keys for conversion and the original
/// text for the optional undo gesture.
///
/// It survives bounded trailing spaces and a bounded suffix of whatever the
/// user typed next; past [`MAX_UNDO_SUFFIX`] chars, or on cursor movement, it
/// is dropped because undo erases backwards from the cursor (see
/// [`super::Engine::key_press`]).
pub struct LastFix<P: Platform> {
    /// One-based native position keeps the optional anchor to four bytes
    /// in each history entry. Missing for keyboard-only replay.
    pub(super) native_position: Option<std::num::NonZeroU32>,
    /// Only confirmed same-layout spelling edits own a history. Entries are
    /// flat snapshots, newest last, each ending at the next original Space.
    pub(super) history: Option<Vec<LastFix<P>>>,
    /// A promoted entry must never use synthetic Backspace fallback.
    pub(super) require_readback: bool,
    /// Exact injected suffix, including its original terminator, for native undo.
    pub(super) expected: String,
    /// Physical keys of the visible final word, including any unchanged prefix.
    pub(super) visible: Vec<Typed<P::Key>>,
    pub(super) visible_layout: Language,
    /// Only explicit layout conversions may be converted again by a double tap.
    pub(super) manual_conversion: bool,
    /// Characters our injection put on screen, terminator included — what has
    /// to come back off.
    pub(super) on_screen: usize,
    /// Original keys let undo reproduce the corrected suffix and trailing spaces.
    pub(super) restore: Vec<Typed<P::Key>>,
    pub(super) restore_layout: Language,
    pub(super) trailing_spaces: Vec<Typed<P::Key>>,
    /// Terminator to press again afterwards; `None` for a completion, which
    /// interrupted a word rather than finishing one.
    pub(super) terminator: Option<P::Key>,
    /// Layout to switch back to, when the correction was the one that changed
    /// it. Restoring the letters without restoring the layout would leave the
    /// user typing the wrong language into the word they just rescued.
    pub(super) layout: Option<Language>,
    /// Everything typed after the correction landed: letters, spaces and
    /// completed words, in order, capped at [`MAX_UNDO_SUFFIX`] chars. Undo
    /// erases this along with the correction and retypes it verbatim, so it
    /// must hold exactly the characters that reached the screen.
    pub(super) suffix: String,
    /// Word buffer after undo: the original unfinished prefix, empty once a
    /// separator has finished the word.
    pub(super) keep: Vec<Typed<P::Key>>,
    /// The reading to stop correcting for the rest of the session. Undo that
    /// only rewrote the screen would be undone again by the next repetition of
    /// the same word (see `complete::suppress`).
    pub(super) suppress: Option<String>,
    /// Automatic planner rule, absent for manual conversion and completion.
    pub(super) rule: Option<&'static str>,
    pub(super) learning_pair: Option<(String, String)>,
}

/// A word the pipelines passed over because the user had already told us to
/// leave it alone, ready for double-tap conversion.
///
/// The keys are kept rather than the decision, because there is no decision
/// yet: explicit conversion preserves the saved exception.
pub struct LastSkip<P: Platform> {
    /// The word as typed, to run the pipelines over once it is off the list.
    pub(super) keys: Vec<Typed<P::Key>>,
    /// The terminator already on screen after it, erased with the word and
    /// pressed again afterwards exactly as on the normal path.
    pub(super) terminator: Option<P::Key>,
    pub(super) trailing_spaces: Vec<Typed<P::Key>>,
    pub(super) layout: Option<Language>,
    /// The reading that is on the list.
    pub(super) word: String,
}

/// A suggestion cycle: candidates for the tracked word and the current choice.
/// A passive preview highlights that choice without changing document text.
///
/// `index == candidates.len()` is the entry past the end — what the user typed
/// — so tapping through the whole list always arrives back at their own text
/// rather than stranding them on the last guess. **That wrap-around is the
/// feature's safety property**: a wrong guess costs a keypress, not a deletion,
/// which is what lets the completer guess at all.
pub struct Cycle<P: Platform> {
    pub(super) preview: bool,
    /// Last highlight acknowledged by the presenter. A tap may already be
    /// preparing another page when the user accepts the visible word.
    pub(super) shown_index: Option<usize>,
    /// The word buffer as the user typed it, before any completion.
    pub(super) typed: Vec<Typed<P::Key>>,
    /// Separators already following a finished word, preserved on every offer.
    pub(super) trailing_spaces: Vec<Typed<P::Key>>,
    pub(super) candidates: Vec<String>,
    pub(super) candidate_langs: Vec<Language>,
    pub(super) index: usize,
    /// The next page starts here after the original-text checkpoint.
    pub(super) resume_index: usize,
    /// Characters the current offer put on screen, to erase for the next one.
    pub(super) on_screen: usize,
    /// Layout currently displayed, checked before every injection.
    pub(super) lang: Language,
    pub(super) original_lang: Language,
    pub(super) correction: bool,
}

impl<P: Platform> LastAction<P> {
    pub(super) fn from_finished_tail(
        tail: &[Typed<P::Key>],
        layout: Option<Language>,
    ) -> Option<Self> {
        let layout = layout?;
        let end = tail.iter().position(|typed| P::is_terminator(typed.key))?;
        let (separator, spaces) = tail[end..].split_first()?;
        (end > 0 && spaces.len() <= MAX_UNDO_SPACES).then(|| Self::Unchanged {
            keys: KeySnapshot::from_slice(&tail[..end]),
            terminator: Some(separator.key),
            trailing_spaces: spaces.to_vec(),
            layout: Some(layout),
        })
    }

    pub(super) fn trailing_spaces_mut(&mut self) -> Option<&mut Vec<Typed<P::Key>>> {
        match self {
            Self::Fixed(fix) => Some(&mut fix.trailing_spaces),
            Self::Skipped(skip) => Some(&mut skip.trailing_spaces),
            Self::Unchanged {
                trailing_spaces, ..
            } => Some(trailing_spaces),
            Self::Selection { .. } => None,
        }
    }
}

impl<P: Platform> Clone for Cycle<P> {
    fn clone(&self) -> Self {
        Self {
            preview: self.preview,
            shown_index: self.shown_index,
            typed: self.typed.clone(),
            trailing_spaces: self.trailing_spaces.clone(),
            candidates: self.candidates.clone(),
            candidate_langs: self.candidate_langs.clone(),
            index: self.index,
            resume_index: self.resume_index,
            on_screen: self.on_screen,
            lang: self.lang,
            original_lang: self.original_lang,
            correction: self.correction,
        }
    }
}

impl<P: Platform> Clone for LastFix<P> {
    fn clone(&self) -> Self {
        Self {
            native_position: self.native_position,
            history: self.history.clone(),
            require_readback: self.require_readback,
            expected: self.expected.clone(),
            visible: self.visible.clone(),
            visible_layout: self.visible_layout,
            manual_conversion: self.manual_conversion,
            on_screen: self.on_screen,
            restore: self.restore.clone(),
            restore_layout: self.restore_layout,
            trailing_spaces: self.trailing_spaces.clone(),
            terminator: self.terminator,
            layout: self.layout,
            keep: self.keep.clone(),
            suppress: self.suppress.clone(),
            rule: self.rule,
            suffix: self.suffix.clone(),
            learning_pair: self.learning_pair.clone(),
        }
    }
}

/// A rewrite is not a retained choice until subsequent trusted typing.
#[derive(Clone)]
pub(super) struct PendingLearning {
    /// A correction's original text; None for an unaccepted completion offer.
    pub(super) from: Option<String>,
    pub(super) record_pair: bool,
    pub(super) to: String,
    pub(super) phrase_boundary: bool,
    pub(super) manual_pair: Option<(String, String)>,
}

/// The user can edit a correction back in place or request alternatives after undo.
pub(super) enum SpellingEdit<K> {
    Corrected(Language, Vec<Typed<K>>),
    Restored(Language),
}

/// A tracked word before the user edits it with Backspace.
pub(super) struct Retype {
    pub(super) original: String,
    pub(super) layout: Language,
    pub(super) backspaced: bool,
}

impl<P: Platform> LastFix<P> {
    pub(super) fn converts_on_double_tap(&self) -> bool {
        self.manual_conversion && self.trailing_spaces.is_empty() && self.suffix.is_empty()
    }

    /// The previous suffix already includes the original word and Space.
    /// Retain only entries whose restored suffix can still fit the undo bound.
    pub(super) fn confirm_spelling(&mut self, prior: Option<LastAction<P>>) {
        if !self.is_automatic_spelling() || self.terminator.is_none() {
            return;
        }
        self.history = Some(Vec::new());
        let Some(LastAction::Fixed(mut previous)) = prior else {
            return;
        };
        let Some(mut history) = previous.history.take() else {
            return;
        };
        if previous.visible_layout != self.restore_layout || !self.suffix.is_empty() {
            return;
        }
        let original = reading::<P>(&self.restore, self.restore_layout);
        if original.chars().count() != self.restore.len()
            || !previous
                .suffix
                .strip_suffix(' ')
                .is_some_and(|tail| tail.ends_with(&original))
        {
            return;
        }
        history.push(previous);
        let mut remaining = MAX_UNDO_SUFFIX;
        let keep = history
            .iter()
            .rev()
            .take_while(|entry| {
                let Some(left) = remaining.checked_sub(entry.suffix.chars().count()) else {
                    return false;
                };
                remaining = left;
                true
            })
            .count();
        history.drain(..history.len() - keep);
        self.history = Some(history);
    }

    pub(super) fn after_verified_undo(self, layout: Language) -> Option<Self> {
        if self.visible_layout != layout {
            return None;
        }
        let mut history = self.history?;
        let mut older = history.pop()?;
        older.suffix.push_str(&self.suffix);
        if older.suffix.chars().count() > MAX_UNDO_SUFFIX {
            return None;
        }
        older.history = Some(history);
        older.require_readback = true;
        Some(older)
    }

    /// Same-layout automatic spelling stores the complete original word.
    pub(super) fn is_automatic_spelling(&self) -> bool {
        self.rule == Some("spelling") && self.restore_layout == self.visible_layout
    }

    pub(super) fn retain_active_layout(&mut self, layout: Language) {
        self.layout = None;
        self.visible_layout = layout;
        // The converted word cannot be reconstructed from keys in the active layout.
        self.visible.clear();
    }
}

/// Listener state, shared by every capture thread of a platform.
pub struct AppState<P: Platform> {
    pub(super) mode: crate::config::AppMode,
    pub(super) practice: bool,
    pub keys: WordBuffer<Typed<P::Key>>,
    pub is_replacing: bool,
    pub(super) replacement_generation: u64,
    pub(super) can_edit_following_word: bool,
    pub(super) capture_after_verified_write: bool,
    pub(super) selection_replacing: bool,
    pub buffered_keys: WordBuffer<Typed<P::Key>>,
    /// Physical keys currently held down. Tracked from press/release events so
    /// injection can wait for the user to lift the keys it is about to retype —
    /// otherwise the OS sees the synthetic press as a duplicate of the
    /// still-held physical key and drops it.
    pub held_keys: HashSet<P::Key>,
    /// Per-reader ownership: several keyboards may hold the same key.
    #[cfg(target_os = "linux")]
    pub(super) device_keys: HashMap<usize, HashSet<P::Key>>,
    /// Caps Lock latch. Together with the held shifts it is what decides
    /// whether a letter came out capitalized.
    pub caps_lock: bool,
    /// When the configured completion modifier went down alone.
    pub completion_down: Option<SystemTime>,
    /// When an action modifier went down with nothing pressed since. `None` once
    /// another key joins it, because that makes it a shortcut rather than a
    /// tap.
    pub action_down: Option<SystemTime>,
    /// When the last completed action tap happened; a second one inside
    /// [`super::DOUBLE_TAP_WINDOW`] is the undo gesture.
    pub last_action_tap: Option<SystemTime>,
    /// An action completed while the current correction was landing.
    pub(super) pending_undo: bool,
    /// Whether the queued action uses double-tap undo/conversion semantics.
    pub(super) pending_conversion: bool,
    pub(super) shortcut_bindings: Option<(String, String, String, String)>,
    /// A key combination shaped like a layout-switch hotkey has been pressed and
    /// the modifiers holding it have not all come back up yet. When they do, the
    /// cached layout is dropped — see [`crate::layout::invalidate`].
    pub layout_hotkey: bool,
    /// What the action double-tap would do to the word the cursor is sitting on,
    /// if it would do anything.
    pub last_action: Option<LastAction<P>>,
    /// The completion cycle in progress, if the user is tapping through guesses.
    pub cycle: Option<Cycle<P>>,
    /// Ordered completion and spelling taps, including those received during an edit.
    pub(super) suggestion_requests: VecDeque<bool>,
    pub(super) suggestion_worker: bool,
    /// Capture this before the asynchronous phrase model can fall behind.
    pub(super) expects_identifier: bool,
    /// Backspace can reopen the just-finished binding.
    pub(super) last_identifier: bool,
    pub(super) word_checks: VecDeque<super::correction_pipeline::WordCheck<P>>,
    pub(super) word_check_worker: bool,
    /// A single replaceable request. Finished words always take priority.
    pub(super) speculate: bool,
    pub(super) last_letter: Option<SystemTime>,
    pub(super) prepared: Option<crate::spell::Prepared>,
    /// Non-Shift presses, Shift chords, and deliberate taps; typing Shift adds no text event.
    pub(super) press_revision: u64,
    /// Total captured text presses, including those aged out of the bounded suffix.
    pub(super) text_presses: u64,
    pub(super) pending_learning: Option<PendingLearning>,
    pub(super) retype: Option<Retype>,
    pub(super) spelling_edit: Option<SpellingEdit<P::Key>>,
    pub(super) phrase: crate::complete::PhraseContext,
    pub(super) completion_use: Option<bool>,
    /// What language the last few finished words were in — the context every
    /// ambiguous decision is missing when it looks at one word on its own.
    ///
    /// Kept here because this is the only place that knows when a word is
    /// finished, and cleared alongside the gestures whenever the cursor moves
    /// somewhere else: the run is a claim about the text being written *here*.
    pub history: History,
    /// Recent physical presses, for deduplicating interleaved evdev readers.
    #[cfg(any(target_os = "linux", test))]
    pub(super) recent_presses: VecDeque<(P::Key, usize, SystemTime)>,
    /// Incremented whenever the cursor or text can no longer be trusted.
    pub(super) generation: u64,
    /// Text/cursor changes, command modifiers, and deliberate taps invalidate queries.
    pub(super) revision: u64,
    pub(super) focus: Option<P::Focus>,
    pub(super) no_fix: bool,
    /// Last known finished word and separators, retained while the next word is typed.
    /// Some(empty) means the tracked word was fully erased; repeated Backspace
    /// must not suppress the next freshly captured word. None means unknown text.
    pub(super) deletion_tail: Option<KeySnapshot<P::Key>>,
    /// Finished word preserved across an earlier correction that retypes it
    /// verbatim, so its own check can still land after that correction.
    pub(super) preserved_word_tail: Option<Vec<Typed<P::Key>>>,
    /// Bounded suffix of tracked text/space presses, so a delayed check can
    /// reconstruct everything typed after the word it is checking.
    pub(super) tracked_text: VecDeque<Typed<P::Key>>,
    /// Only keys since the most recent write can be literal phrase evidence.
    pub(super) last_write: u64,
}

impl<P: Platform> AppState<P> {
    pub(super) fn new() -> Self {
        Self {
            mode: crate::config::AppMode::Full,
            practice: false,
            keys: WordBuffer::new(),
            is_replacing: false,
            replacement_generation: 0,
            can_edit_following_word: false,
            capture_after_verified_write: false,
            selection_replacing: false,
            buffered_keys: WordBuffer::new(),
            held_keys: HashSet::new(),
            #[cfg(target_os = "linux")]
            device_keys: HashMap::new(),
            caps_lock: false,
            completion_down: None,
            action_down: None,
            last_action_tap: None,
            pending_undo: false,
            pending_conversion: false,
            shortcut_bindings: None,
            layout_hotkey: false,
            last_action: None,
            cycle: None,
            suggestion_requests: VecDeque::new(),
            suggestion_worker: false,
            expects_identifier: false,
            last_identifier: false,
            word_checks: VecDeque::new(),
            word_check_worker: false,
            speculate: false,
            last_letter: None,
            prepared: None,
            press_revision: 0,
            text_presses: 0,
            pending_learning: None,
            retype: None,
            spelling_edit: None,
            phrase: crate::complete::PhraseContext::default(),
            completion_use: None,
            history: History::default(),
            #[cfg(any(target_os = "linux", test))]
            recent_presses: VecDeque::new(),
            generation: 0,
            revision: 0,
            focus: None,
            no_fix: false,
            deletion_tail: None,
            preserved_word_tail: None,
            tracked_text: VecDeque::new(),
            last_write: 0,
        }
    }

    /// Ignore mirrored device reports using their event timestamps. Delivery
    /// can be delayed or reordered between readers; processing time would make
    /// genuine repeated letters and spaces in a queued batch look duplicated.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn duplicate_press(
        &mut self,
        device: usize,
        key: P::Key,
        repeat: bool,
        timestamp: SystemTime,
        window: Option<Duration>,
    ) -> bool {
        let Some(window) = window.filter(|_| !repeat) else {
            return false;
        };
        if self
            .recent_presses
            .iter()
            .rev()
            .any(|&(seen, source, time)| {
                seen == key
                    && source != device
                    && timestamp
                        .duration_since(time)
                        .unwrap_or_else(|error| error.duration())
                        < window
            })
        {
            // A delayed mirror can arrive after another reader's release.
            // Deduplicate text without losing this source's physical hold.
            self.held_keys.insert(key);
            return true;
        }
        // One reader can dispatch a whole batch before another starts.
        const HISTORY_LIMIT: usize = 64;
        if self.recent_presses.len() == HISTORY_LIMIT {
            self.recent_presses.pop_front();
        }
        self.recent_presses.push_back((key, device, timestamp));
        false
    }

    /// A boundary confirms the chosen word, even when it arrived during the edit.
    pub(super) fn accept_offer(&mut self, chosen: &str, manual_pair: Option<&(String, String)>) {
        if !self.practice && self.mode == crate::config::AppMode::Full {
            crate::personal::record_word(chosen);
            if let Some((from, to)) = manual_pair {
                crate::personal::record_explicit_confusion(from, to);
            }
        }
        self.finish_completion_use(true);
        self.retain_phrase_word(chosen);
    }

    /// A successful offer is resolved once, independently of the visual cycle
    /// (which ordinary typing clears before the word-ending handler runs).
    pub(super) fn finish_completion_use(&mut self, accepted: bool) {
        if let Some(first) = self.completion_use.take() {
            use crate::personal::{record_use, UseEvent};
            record_use(if accepted {
                UseEvent::Accepted
            } else {
                UseEvent::Abandoned
            });
            if accepted && first {
                record_use(UseEvent::FirstChoice);
            }
        }
    }

    pub(super) fn retain_phrase_word(&mut self, word: &str) {
        if !self.practice && self.mode == crate::config::AppMode::Full {
            self.phrase
                .observe(word, crate::config::Config::global().personal_enabled);
        } else {
            self.phrase.clear();
        }
    }

    /// Whether a letter pressed right now would come out capitalized.
    pub(super) fn shift_active(&self) -> bool {
        let held =
            self.held_keys.contains(&P::SHIFT_LEFT) || self.held_keys.contains(&P::SHIFT_RIGHT);
        held != self.caps_lock
    }

    /// Record one character that reached the screen after a correction.
    /// Drops the correction once the bounded suffix is full — undo cannot
    /// erase backwards across more text than that.
    pub(super) fn push_fix_suffix(&mut self, ch: char) {
        if let Some(LastAction::Fixed(fix)) = &mut self.last_action {
            if fix.suffix.chars().count() >= MAX_UNDO_SUFFIX {
                self.last_action = None;
            } else {
                fix.suffix.push(ch);
            }
        }
    }

    /// Record the character that one typed key put on screen. Resolving the
    /// key needs the live layout; without one, the correction can no longer
    /// be trusted for undo.
    pub(super) fn push_fix_suffix_key(&mut self, typed: Typed<P::Key>, layout: Option<Language>) {
        if !matches!(self.last_action, Some(LastAction::Fixed(_))) {
            return;
        }
        match layout.and_then(|lang| visible_char::<P>(typed, lang)) {
            Some(ch) => self.push_fix_suffix(ch),
            None => self.last_action = None,
        }
    }

    /// Forget the last character of the tracked suffix after a backspace.
    /// Once nothing after the correction remains, the next erased character
    /// reaches into the correction itself — the correction can no longer be
    /// undone.
    pub(super) fn pop_fix_suffix(&mut self) {
        if let Some(LastAction::Fixed(fix)) = &mut self.last_action {
            if fix.suffix.pop().is_none() {
                self.last_action = None;
            } else if fix.suffix.chars().all(|ch| ch == ' ') {
                fix.trailing_spaces.truncate(fix.suffix.len());
            }
        }
    }

    /// Add a key to whichever buffer is live: the word being typed, or the one
    /// holding what the user got in while a correction was landing.
    pub(super) fn push_key(&mut self, typed: Typed<P::Key>) {
        if self.captures_replacement() {
            self.buffered_keys.push(typed);
        } else {
            self.keys.push(typed);
        }
    }

    /// A canceled worker still owns the injector, but cannot consume a new context's typing.
    pub(super) fn captures_replacement(&self) -> bool {
        self.is_replacing && self.replacement_generation == self.generation
    }

    pub(super) fn track_text_press(&mut self, typed: Typed<P::Key>) {
        self.text_presses = self.text_presses.wrapping_add(1);
        self.tracked_text.push_back(typed);
        if self.tracked_text.len() > 256 {
            self.tracked_text.pop_front();
        }
    }

    pub(super) fn invalidate_text(&mut self) {
        P::fade_feedback();
        crate::personal::reset_key_timing();
        self.finish_completion_use(false);
        self.revision = self.revision.wrapping_add(1);
        self.generation = self.generation.wrapping_add(1);
        self.keys.clear();
        self.buffered_keys.clear();
        self.word_checks.clear();
        self.speculate = false;
        self.last_letter = None;
        self.prepared = None;
        self.expects_identifier = false;
        self.last_identifier = false;
        self.forget_gestures();
        self.pending_learning = None;
        self.retype = None;
        self.spelling_edit = None;
        self.deletion_tail = None;
        self.preserved_word_tail = None;
        self.tracked_text.clear();
        self.phrase.clear();
        self.history.clear();
        self.no_fix = true;
    }

    /// Preserve held keys and known word boundaries across a pause or mode change.
    pub(super) fn interrupt_capture(&mut self) {
        let at_boundary = !self.no_fix && self.keys.is_empty() && !self.captures_replacement();
        self.start_new_context();
        self.no_fix = !at_boundary;
    }

    /// Cancel everything tied to the old cursor while accepting newly typed
    /// text immediately. No pre-existing text is included in the new buffer.
    pub(super) fn start_new_context(&mut self) {
        self.invalidate_text();
        self.action_down = None;
        self.completion_down = None;
        self.no_fix = false;
    }
}

impl<P: Platform> Replaceable for AppState<P> {
    fn set_replacing(&mut self, replacing: bool) {
        self.is_replacing = replacing;
        if !replacing {
            self.can_edit_following_word = false;
            self.capture_after_verified_write = false;
            self.selection_replacing = false;
            P::injection_finished();
        }
    }
    fn clear_buffered(&mut self) {
        self.buffered_keys.clear();
    }
}

pub(super) fn hebrew_char<P: Platform>(typed: Typed<P::Key>) -> Option<char> {
    crate::keymap::hebrew_char_shifted(
        P::english_char(typed.key, typed.shift),
        P::hebrew_char(typed.key),
        typed.shift,
    )
}

/// The text a key sequence spells under `lang`, capitals included — what was on
/// screen before a correction rewrote it.
///
/// The capitals matter on macOS and Windows, where this *is* what gets typed
/// back; on Linux the restore path replays the user's keys instead and this is
/// only read for the history and the suppression list. Shared anyway, because a
/// history that shows `Shalom` on two platforms and `shalom` on the third is a
/// difference nobody chose.
pub fn reading<P: Platform>(keys: &[Typed<P::Key>], lang: Language) -> String {
    keys.iter()
        .filter_map(|&t| visible_char::<P>(t, lang))
        .collect()
}

pub(super) fn visible_char<P: Platform>(t: Typed<P::Key>, lang: Language) -> Option<char> {
    match lang {
        _ if P::is_terminator(t.key) => Some(if P::is_line_break(t.key) { '\n' } else { ' ' }),
        Language::English => {
            P::english_char(t.key, t.shift)
                .map(|c| if t.shift { c.to_ascii_uppercase() } else { c })
        }
        Language::Hebrew => hebrew_char::<P>(t),
    }
}

pub(super) fn non_empty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}
