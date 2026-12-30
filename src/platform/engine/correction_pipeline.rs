//! Automatic correction, explicit suggestions, and replacement planning.

use super::injection::{Commit, RetryContext};
use super::word_buffer::{
    hebrew_char, non_empty, KeySnapshot, Retype, SpellingEdit, MAX_SUGGESTION_REQUESTS,
    MAX_UNDO_SPACES, MAX_UNDO_SUFFIX,
};
use super::{
    reading, AppState, Cycle, Engine, LastAction, LastFix, LastSkip, Plan, Platform, Typed,
};
use crate::dictionary::{
    all_completion_candidates, check_and_correct_in_context, correction_candidates,
    declined_by_list, Fix,
};
use crate::types::{lock_forgiving, AutomaticCheck, FixKind, Language};
use std::collections::HashSet;
use std::sync::{Arc, MutexGuard};

impl<P: Platform> Cycle<P> {
    fn advance(&mut self) {
        let count = self.candidates.len();
        if self.index >= count {
            self.index = self.resume_index;
        } else if self.index + 1 == count
            || (self.index + 1).is_multiple_of(crate::complete::MAX_CANDIDATES)
        {
            self.resume_index = (self.index + 1) % count;
            self.index = count;
        } else {
            self.index += 1;
        }
    }
}

// A live check owns its fresh observation. Only replay needs to share one
// observation among several checks (native focus handles need not be Clone).
enum CheckFocus<T> {
    Live(T),
    Replay(Arc<T>),
}

impl<T> CheckFocus<T> {
    fn target(&self) -> &T {
        match self {
            Self::Live(target) => target,
            Self::Replay(target) => target,
        }
    }
}

pub(super) struct WordCheck<P: Platform> {
    keys: KeySnapshot<P::Key>,
    key: P::Key,
    shift: bool,
    focus: Option<CheckFocus<P::Focus>>,
    mode: crate::config::AppMode,
    layout: Option<Language>,
    generation: u64,
    presses: u64,
    text_presses: u64,
    retyped_from: Option<String>,
    prepared: Option<crate::spell::Prepared>,
}

impl<P: Platform> AppState<P> {
    pub(super) fn can_remember_retype(&self, config: &crate::config::Config) -> bool {
        self.retype.is_none()
            && !self.no_fix
            && config.personal_enabled
            && config.automatic_spelling_enabled()
            && !self.practice
            && self.mode == crate::config::AppMode::Full
            && self.keys.len() >= config.spell_min_len.max(4)
    }

    pub(super) fn remember_retype(&mut self, layout: Option<Language>) {
        self.retype = layout.and_then(|layout| {
            retype_reading::<P>(&self.keys, layout).map(|original| Retype {
                original,
                layout,
                backspaced: false,
            })
        });
    }

    fn enqueue_word_check(&mut self, check: WordCheck<P>) {
        // Capture and replay share this guard. A worker may still be
        // checking an earlier word, or layout-only mode may have no phrases.
        // Keep only one bit. Neither the name nor its spelling trains a pair.
        let english = check.layout == Some(Language::English);
        let mut bytes = [0u8; 6];
        let keyword = english
            && (2..=bytes.len()).contains(&check.keys.len())
            && check.keys.iter().zip(&mut bytes).all(|(key, out)| {
                let Some(ch) =
                    P::english_char(key.key, key.shift).filter(char::is_ascii_alphabetic)
                else {
                    return false;
                };
                *out = ch.to_ascii_lowercase() as u8;
                true
            })
            && crate::dictionary::declaration_keyword(
                std::str::from_utf8(&bytes[..check.keys.len()]).unwrap(),
            );
        let binding = std::mem::replace(&mut self.expects_identifier, keyword);
        self.last_identifier = english && binding;
        // Shift+Space keeps just this word, even during buffered replay.
        if check.shift || keyword || self.last_identifier {
            self.retype = None;
            self.history.clear();
            self.phrase.clear();
            return;
        }
        if self.word_checks.len() >= MAX_UNDO_SUFFIX {
            self.word_checks.pop_front();
        }
        self.word_checks.push_back(check);
    }

    /// Replayed text still needs the ordinary checks its Space presses requested.
    pub(super) fn recheck_replayed_words(
        &mut self,
        text: &[Typed<P::Key>],
        first_complete: bool,
        focus: Option<Arc<P::Focus>>,
        layout: Option<Language>,
    ) {
        if self.mode == crate::config::AppMode::ManualOnly
            || self.focus.as_ref() != focus.as_deref()
        {
            return;
        }
        let mut start = 0;
        for (end, typed) in text.iter().enumerate() {
            if !P::is_terminator(typed.key) {
                continue;
            }
            if P::is_line_break(typed.key) {
                return;
            }
            let following = text.len() - end - 1;
            if (first_complete || start > 0)
                && end > start
                && end - start <= crate::types::MAX_WORD_KEYS
                && following <= MAX_UNDO_SUFFIX
            {
                self.enqueue_word_check(WordCheck {
                    keys: KeySnapshot::from_slice(&text[start..end]),
                    key: typed.key,
                    shift: typed.shift,
                    focus: focus.clone().map(CheckFocus::Replay),
                    mode: self.mode,
                    layout,
                    generation: self.generation,
                    presses: self.press_revision.wrapping_sub(following as u64),
                    text_presses: self.text_presses.wrapping_sub(following as u64),
                    retyped_from: None,
                    prepared: None,
                });
            }
            start = end + 1;
        }
    }
}

fn retype_reading<P: Platform>(keys: &[Typed<P::Key>], layout: Language) -> Option<String> {
    let text = reading::<P>(keys, layout);
    if text.chars().count() != keys.len() {
        return None;
    }
    let (start, end) = crate::dictionary::frame_bounds_for_layout(&text, layout);
    let body: String = text.chars().skip(start).take(end - start).collect();
    let word = crate::dictionary::trim_sentence_punctuation(&body, layout);
    let plain = match layout {
        Language::English => {
            word.bytes().all(|c| c.is_ascii_alphabetic())
                && word.bytes().any(|c| c.is_ascii_lowercase())
        }
        Language::Hebrew => word.chars().all(|c| ('א'..='ת').contains(&c)),
    };
    (plain && !word.is_empty()).then(|| word.to_ascii_lowercase())
}

/// Undo exceptions use the same word boundaries as automatic correction.
fn undo_word(text: &str, language: Language) -> Option<String> {
    non_empty(crate::dictionary::undo_word(text, language).to_owned())
}

impl<P: Platform> Engine<P> {
    pub(super) fn completion_correction(
        &self,
        from: &str,
        to: &str,
        original: Language,
        candidate: Language,
        correction: bool,
    ) -> Option<(String, String)> {
        let from = crate::personal::correction_word(from);
        let to = crate::personal::correction_word(to);
        let dict = if original == Language::English {
            self.en_dict
        } else {
            self.he_dict
        };
        let protected = dict.contains(&from)
            && (original != Language::English
                || crate::spell::reviewed_repair(&from, dict).is_none());
        let letters = |word: &str| {
            !word.is_empty()
                && word.chars().all(|c| match original {
                    Language::English => c.is_ascii_alphabetic(),
                    Language::Hebrew => ('א'..='ת').contains(&c),
                })
        };
        // Finishing a prefix is not a spelling vote; explicit repairs may add letters.
        (original == candidate
            && (correction || to.chars().count() <= from.chars().count())
            && !(correction && protected)
            && to != from
            && letters(&from)
            && letters(&to))
        .then_some((from, to))
    }

    /// Space checks a finished word; Enter accepts an offer and clears context.
    pub(super) fn word_finished<'a>(
        self: &'a Arc<Self>,
        mut st: MutexGuard<'a, AppState<P>>,
        key: P::Key,
        shift: bool,
        focus: Option<P::Focus>,
        config: &crate::config::Config,
    ) {
        let prepared = st.prepared.take();
        st.last_letter = None;
        if st.captures_replacement() {
            st.buffered_keys.push(Typed { key, shift });
            if st.buffered_keys.is_empty() {
                // Overflow discarded the visible suffix, so its erase count is unknown.
                st.invalidate_text();
            }
            return;
        }
        // A correction stays undoable while the user types into the next
        // word; the terminator joins the tracked suffix.
        let line_break = P::is_line_break(key);
        let needs_layout = if line_break {
            !st.keys.is_empty() && st.pending_learning.is_some()
        } else {
            !st.keys.is_empty() || matches!(st.last_action, Some(LastAction::Fixed(_)))
        };
        // Checking permission can query the foreground native control.
        // Let releases, clicks and newer input cancel both OS reads.
        let needs_permission = !st.keys.is_empty()
            || (!line_break
                && (st.last_action.is_some()
                    || matches!(st.spelling_edit, Some(SpellingEdit::Restored(_)))));
        let (layout, allowed) = if needs_permission {
            let Some((next, result)) = self.query_unlocked(st, || {
                (
                    needs_layout.then(P::current_layout).flatten(),
                    P::input_allowed(),
                )
            }) else {
                return;
            };
            st = next;
            result
        } else {
            (None, true)
        };
        if needs_layout && !line_break {
            st.push_fix_suffix_key(Typed { key, shift }, layout);
        }
        if st.keys.is_empty() {
            // An overlong token empties the buffer but keeps its give-up flag.
            st.keys.clear();
            // A manual mid-word conversion leaves no word to recheck, but
            // spaces still belong to its undo payload.
            st.no_fix = false;
            if P::is_line_break(key) {
                st.invalidate_text();
                st.no_fix = false;
            } else if st.last_action.is_some()
                || matches!(st.spelling_edit, Some(SpellingEdit::Restored(_)))
            {
                if st.focus != focus || !allowed {
                    st.invalidate_text();
                    st.no_fix = false;
                } else if let Some(spaces) = st
                    .last_action
                    .as_mut()
                    .and_then(LastAction::trailing_spaces_mut)
                {
                    spaces.push(Typed { key, shift });
                    if let Some(LastAction::Fixed(fix)) = &mut st.last_action {
                        fix.keep.clear();
                    }
                }
            }
            if let Some(tail) = &mut st.deletion_tail {
                if tail.len() < crate::types::MAX_WORD_KEYS + MAX_UNDO_SPACES {
                    tail.push(Typed { key, shift });
                } else {
                    st.deletion_tail = None;
                }
            }
            return;
        }
        if std::mem::take(&mut st.no_fix) || !self.control.is_enabled() {
            st.retype = None;
            // Suppressing an automatic edit must not discard the user's next
            // explicit opportunity to convert the freshly tracked word.
            if !P::is_line_break(key)
                && self.control.is_enabled()
                && allowed
                && st.focus == focus
                && (!P::requires_focus() || focus.is_some())
            {
                st.last_action = Some(LastAction::Unchanged {
                    keys: KeySnapshot::from_slice(&st.keys),
                    terminator: Some(key),
                    trailing_spaces: Vec::new(),
                    layout,
                });
            }
            st.keys.clear();
            st.deletion_tail = None;
            st.phrase.clear();
            if P::is_line_break(key) {
                st.invalidate_text();
                st.no_fix = false;
            }
            return;
        }
        if !allowed || (P::requires_focus() && st.focus.is_none()) || st.focus != focus {
            st.invalidate_text();
            // This terminator already ended the untrusted word.
            st.no_fix = false;
            return;
        }

        if let Some(pending) = st.pending_learning.take() {
            if pending.from.is_none() {
                if let Some(lang) = layout {
                    let chosen = pending
                        .to
                        .rsplit(char::is_whitespace)
                        .next()
                        .unwrap_or_default();
                    if chosen == reading::<P>(&st.keys, lang) {
                        // An explicitly chosen word must not be autocorrected on acceptance.
                        st.history.push(lang);
                        st.accept_offer(chosen, pending.manual_pair.as_ref());
                        let mut tail = KeySnapshot::from_slice(&st.keys);
                        tail.push(Typed { key, shift });
                        st.deletion_tail = Some(tail);
                        if P::is_line_break(key) {
                            st.invalidate_text();
                            st.no_fix = false;
                        } else if let Some(LastAction::Fixed(fix)) = &mut st.last_action {
                            fix.trailing_spaces.push(Typed { key, shift });
                            fix.keep.clear();
                        }
                        st.keys.clear();
                        return;
                    }
                }
            }
        }

        // The physical Enter already reached the app; never erase or replay it.
        if P::is_line_break(key) {
            st.invalidate_text();
            st.no_fix = false;
            return;
        }

        st.finish_completion_use(false);
        let mut tail = KeySnapshot::from_slice(&st.keys);
        tail.push(Typed { key, shift });
        st.deletion_tail = Some(tail);
        let restored = matches!(st.spelling_edit.take(), Some(SpellingEdit::Corrected(lang, original))
            if Some(lang) == layout && original == *st.keys);
        if restored || st.mode == crate::config::AppMode::ManualOnly {
            st.retype = None;
            st.last_action = Some(LastAction::Unchanged {
                keys: KeySnapshot::from_slice(&st.keys),
                terminator: Some(key),
                trailing_spaces: Vec::new(),
                layout,
            });
            st.keys.clear();
            st.phrase.clear();
            return;
        }
        let retyped_from = st
            .retype
            .take()
            .filter(|retype| retype.backspaced && Some(retype.layout) == layout)
            .map(|retype| retype.original);
        if st.can_remember_retype(config) {
            st.remember_retype(layout);
        }
        if st.last_action.is_none() {
            st.last_action = Some(LastAction::Unchanged {
                keys: KeySnapshot::from_slice(&st.keys),
                terminator: Some(key),
                trailing_spaces: Vec::new(),
                layout,
            });
        }
        let check = WordCheck {
            prepared,
            keys: KeySnapshot::from_slice(&st.keys),
            key,
            shift,
            focus: focus.map(CheckFocus::Live),
            mode: st.mode,
            layout,
            generation: st.generation,
            presses: st.press_revision,
            text_presses: st.text_presses,
            retyped_from,
        };
        st.enqueue_word_check(check);
        st.keys.clear();
        self.wake_word_check_worker(st);
    }

    pub(crate) fn ensure_word_check_worker(self: &Arc<Self>) {
        self.wake_word_check_worker(self.lock());
    }

    pub(super) fn wake_word_check_worker(self: &Arc<Self>, mut st: MutexGuard<'_, AppState<P>>) {
        // Explicit requests and visible offers take priority over automatic checks.
        if st.word_check_worker
            || (st.word_checks.is_empty() && !st.speculate)
            || st.is_replacing
            || st.suggestion_worker
            || !st.suggestion_requests.is_empty()
            || st.cycle.is_some()
        {
            return;
        }
        st.word_check_worker = true;
        drop(st);
        // One sleeping receiver per active listener. Only the transition from
        // idle to working sends a wakeup, so even a burst needs one slot.
        // Only the idle-to-working transition can install the sender. Keep
        // the slot empty on failure so the next word can retry.
        if self.word_worker.get().is_none() {
            let (wake, requests) = std::sync::mpsc::sync_channel(1);
            let listener = Arc::downgrade(self);
            if super::launch(move || {
                while requests.recv().is_ok() {
                    let Some(engine) = listener.upgrade() else {
                        break;
                    };
                    // The engine keeps a single sender for its lifetime. Keep
                    // its receiver alive across an unwind, discard the stale
                    // batch and require a fresh boundary before trying again.
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        engine.drain_word_checks();
                    }))
                    .is_err()
                    {
                        let mut st = engine.lock();
                        st.word_check_worker = false;
                        st.invalidate_text();
                    }
                }
            }) {
                let _ = self.word_worker.set(wake);
            }
        }
        if !self
            .word_worker
            .get()
            .is_some_and(|worker| worker.try_send(()).is_ok())
        {
            let mut st = self.lock();
            st.word_check_worker = false;
            st.invalidate_text();
        }
    }

    fn drain_word_checks(self: &Arc<Self>) {
        loop {
            let mut st = self.lock();
            if st.is_replacing
                || st.suggestion_worker
                || !st.suggestion_requests.is_empty()
                || st.cycle.is_some()
            {
                st.word_check_worker = false;
                return;
            }
            let Some(mut check) = st.word_checks.pop_front() else {
                if std::mem::take(&mut st.speculate) {
                    let generation = st.generation;
                    let revision = st.press_revision;
                    let keys = st.keys.to_vec();
                    drop(st);
                    let word = reading::<P>(&keys, Language::English).to_ascii_lowercase();
                    let current = |state: &AppState<P>| {
                        state.generation == generation
                            && state.press_revision == revision
                            && !state.is_replacing
                            && !state.suggestion_worker
                            && state.cycle.is_none()
                            && state.word_checks.is_empty()
                    };
                    if word.len() == keys.len()
                        && !self.en_dict.contains(&word)
                        && crate::spell::reviewed_repair(&word, self.en_dict).is_none()
                    {
                        let config = crate::config::Config::global();
                        let prepared =
                            crate::spell::Prepared::scan(word, &config, || !current(&self.lock()));
                        let mut state = self.lock();
                        if current(&state) {
                            state.prepared = prepared;
                        }
                    }
                    continue;
                }
                st.word_check_worker = false;
                return;
            };
            // Expired checks cannot land; do not delay newer words with their searches.
            if st.generation != check.generation
                || st.press_revision.wrapping_sub(check.presses) > MAX_UNDO_SUFFIX as u64
            {
                continue;
            }
            // Earlier queued words have now supplied the context that fast typing missed.
            let run = st.history.run();
            let mut phrase = st.phrase.clone();
            phrase.prepared = check.prepared.take().map(Arc::new);
            drop(st);
            self.check_word(check, run, phrase);
        }
    }

    fn check_word(
        self: &Arc<Self>,
        check: WordCheck<P>,
        run: crate::dictionary::Run,
        phrase: crate::complete::PhraseContext,
    ) {
        let WordCheck {
            prepared: _,
            keys,
            key,
            shift,
            focus,
            mode,
            layout,
            generation,
            presses,
            text_presses,
            retyped_from,
        } = check;
        #[cfg(test)]
        super::tests::pause_word_check();
        // Count the live observation once. Preview layouts and recursive
        // searches over the same keys say nothing about backend health.
        if layout.is_some() {
            crate::layout::reset_layout_failures();
        } else {
            crate::layout::record_layout_failure();
        }
        // Pure search must not block releases or cancellation on the state lock.
        let mut trace = super::trace::Trace::start();
        let outcome = check_and_correct_in_context(
            &keys,
            |t: Typed<P::Key>| P::english_char(t.key, t.shift),
            hebrew_char::<P>,
            |t: Typed<P::Key>| t.shift,
            run,
            self.en_dict,
            self.he_dict,
            layout,
            mode == crate::config::AppMode::LayoutOnly,
            Some(&phrase),
            |_| crate::layout::LayoutSwitch::Switched,
        );
        if let Some(trace) = &trace {
            trace.search(layout, phrase.previous_word().is_some(), &outcome);
        }
        // Release the snapshot before retaining this word in the live context.
        drop(phrase);
        let Some(mut st) =
            self.captured_state(generation, crate::timing::injection().held_release_timeout)
        else {
            return;
        };
        // Following text is everything typed after the checked word while
        // search ran, reconstructed from tracked presses and verified
        // against the checked word itself. That covers extra spaces, an
        // unfinished next word, and whole finished words typed in between.
        // Words reconstructed by editing fall back to the deletion tail.
        // Verified edits below decline shapes they cannot match natively.
        let following_of = |st: &AppState<P>| -> Option<(Vec<Typed<P::Key>>, bool)> {
            let delta = st.press_revision.wrapping_sub(presses);
            // A modifier advances the press revision without moving the caret.
            // Never let an earlier copy of a word satisfy a shifted text offset.
            if delta != st.text_presses.wrapping_sub(text_presses) {
                return None;
            }
            let delta = delta as usize;
            // Fallback for words whose on-screen keys were reconstructed
            // (backspace recovery, kept words after a correction): the
            // deletion tail still describes them exactly.
            let fallback = |st: &AppState<P>| -> Option<(Vec<Typed<P::Key>>, bool)> {
                let tail = st.deletion_tail.as_ref()?;
                if !tail.starts_with(&keys)
                    || tail.get(keys.len()).is_none_or(|typed| typed.key != key)
                {
                    return None;
                }
                let spaces = tail.len() - (keys.len() + 1);
                if delta != spaces + st.keys.len()
                    || spaces + st.keys.len() > MAX_UNDO_SUFFIX
                    || !tail[keys.len() + 1..]
                        .iter()
                        .all(|typed| P::is_terminator(typed.key) && !P::is_line_break(typed.key))
                {
                    return None;
                }
                let mut following = tail[keys.len() + 1..].to_vec();
                following.extend_from_slice(&st.keys);
                Some((following, false))
            };
            if delta > MAX_UNDO_SUFFIX || st.tracked_text.len() < delta + keys.len() + 1 {
                return fallback(st);
            }
            let start = st.tracked_text.len() - delta;
            let Some(checked_start) = start.checked_sub(keys.len() + 1) else {
                return fallback(st);
            };
            if !st.tracked_text.range(checked_start..start - 1).eq(&keys) {
                return fallback(st);
            }
            let Some(terminator) = st.tracked_text.get(checked_start + keys.len()) else {
                return fallback(st);
            };
            if terminator.key != key {
                return fallback(st);
            }
            let following: Vec<_> = st.tracked_text.iter().skip(start).copied().collect();
            // A finished word inside the following text needs its own check
            // after this one; spaces-only and unfinished-word tails do not.
            let preserved = following
                .iter()
                .skip_while(|typed| P::is_terminator(typed.key))
                .any(|typed| P::is_terminator(typed.key));
            Some((following, preserved))
        };
        if st.generation != generation {
            return;
        }
        let following = following_of(&st);
        if st.is_replacing || following.is_none() {
            if st.is_replacing {
                // An earlier correction may preserve several queued words verbatim.
                // Defer checks whose captured text or reconstructed tail still matches.
                let preserved = st.preserved_word_tail.as_ref().map(|tail| {
                    let end = tail
                        .iter()
                        .rposition(|typed| !P::is_terminator(typed.key))
                        .map_or(0, |index| index + 1);
                    end == keys.len()
                        && tail[..end]
                            .iter()
                            .zip(&keys)
                            .all(|(a, b)| a.key == b.key && a.shift == b.shift)
                });
                if preserved == Some(true) || following.is_some() {
                    st.word_checks.push_front(WordCheck {
                        prepared: None,
                        keys,
                        key,
                        shift,
                        focus,
                        mode,
                        layout,
                        generation,
                        presses,
                        text_presses,
                        retyped_from,
                    });
                }
            }
            return;
        }
        let revision = st.revision;
        let focus_presses = st.press_revision;
        drop(st);
        // An obsolete search must not invalidate text captured during its focus query.
        let (current_focus, current_mode) = self.read_focus();
        let current_layout = P::current_layout();
        let Some(mut st) =
            self.captured_state(generation, crate::timing::injection().held_release_timeout)
        else {
            return;
        };
        if st.generation != generation
            || st.is_replacing
            || st.revision.wrapping_sub(revision) != st.press_revision.wrapping_sub(focus_presses)
        {
            return;
        }
        let Some((following, preserved_word)) = following_of(&st) else {
            return;
        };
        if current_mode != Some(mode) {
            if let Some(trace) = trace {
                trace.cancel("mode_changed");
            }
            st.invalidate_text();
            return;
        }
        // A confirmed departure retires the old action as well as this
        // search. Returning to the same field must not revive conversion,
        // undo, or phrase context from before the switch.
        if st.focus != current_focus {
            if let Some(trace) = trace {
                trace.cancel("focus_changed");
            }
            *lock_forgiving(&self.control.last_check) = Some(AutomaticCheck::FocusChanged);
            st.interrupt_capture();
            return;
        }
        if current_layout != layout {
            if let Some(trace) = trace {
                trace.cancel("layout_changed");
            }
            return;
        }
        if current_focus.as_ref() != focus.as_ref().map(CheckFocus::target)
            || st.mode != mode
            || !self.control.is_enabled()
        {
            return;
        }
        st.practice = self
            .control
            .practice_open
            .load(std::sync::atomic::Ordering::Relaxed)
            && current_focus.as_ref().is_some_and(P::is_own_focus);
        if st.practice || st.mode != crate::config::AppMode::Full {
            st.phrase.clear();
        }

        let keep = st.keys.to_vec();
        let leading_spaces = following
            .iter()
            .take_while(|typed| P::is_terminator(typed.key) && !P::is_line_break(typed.key))
            .count();
        let extended = following.iter().any(|typed| !P::is_terminator(typed.key));
        let note = outcome.fix.as_ref().map(|fix| note_of::<P>(&keys, fix));
        let rep = replacement::<P>(&keys, outcome.fix);
        // A proposed replacement only supplies evidence after delivery. An
        // unsupported retype cannot establish a run or teach the proposed word.
        if note.is_some() && (rep.is_none() || (extended && !P::VERIFIED_REPLACEMENT)) {
            if let Some(trace) = trace {
                trace.cancel("unsupported");
            }
            *lock_forgiving(&self.control.last_check) = Some(AutomaticCheck::Unsupported);
            return;
        }
        if let Some(trace) = &mut trace {
            trace.validated(rep.is_some());
        }
        let details = format!("Reason: {}\n{}", outcome.reason, outcome.details);
        let rule = outcome.rule;
        let abstain = outcome.abstain;
        if let Some(mut rep) = rep {
            let mut undo = undo_of::<P>(&keys, &rep, Some(key));
            undo.rule = rule;
            if rule != Some("abbreviation") {
                undo.learning_pair = note
                    .as_ref()
                    .map(|(from, to, _)| (from.clone(), to.clone()));
            }
            // +1 for the terminator the user physically typed, which is erased
            // along with the word and pressed again afterwards.
            let erase = rep.erase + 1 + following.len();
            let source_layout = rep.previous_layout.unwrap_or(rep.target_layout);
            // When the next word has started, keep its text and the active
            // keyboard intact. Only an exact native edit can do that.
            let deferred_layout = rep
                .previous_layout
                .filter(|_| !extended)
                .map(|_| rep.target_layout);
            if extended && rep.previous_layout.is_some() {
                undo.retain_active_layout(source_layout);
            }
            let mut retry = RetryContext::capture(&st, Some(source_layout));
            if following.is_empty() {
                retry.keys.clear();
                if !matches!(retry.last_action, Some(LastAction::Fixed(_))) {
                    retry.last_action = Some(LastAction::Unchanged {
                        keys: keys.clone(),
                        terminator: Some(key),
                        trailing_spaces: Vec::new(),
                        layout: Some(source_layout),
                    });
                }
            }
            let source = reading::<P>(&keys, source_layout);
            let suffix = reading::<P>(&following, source_layout);
            let expected = format!(
                "{} {suffix}",
                source
                    .chars()
                    .skip(keys.len() - rep.erase)
                    .collect::<String>()
            );
            let continued = !following.is_empty();
            if continued {
                let mut tail = vec![Typed { key, shift }];
                tail.extend_from_slice(&following);
                P::append_retype(&mut rep.retype, P::retype_original(&tail, source_layout));
                undo.suffix = suffix;
                undo.trailing_spaces = following[..leading_spaces].to_vec();
            }
            if preserved_word {
                // The intervening finished word stays on screen verbatim;
                // keep its tail so its own check can land after this one.
                st.preserved_word_tail = st.deletion_tail.as_deref().map(<[_]>::to_vec);
            }
            st.keys.clear();
            self.start_replacement(
                st,
                Plan {
                    verify: extended.then_some(source_layout),
                    expected,
                    erase,
                    retype: rep.retype,
                    terminator: (!continued).then_some(key),
                },
                keep,
                Some(undo),
                note.map(|(from, to, kind)| Commit::Fix {
                    from,
                    to,
                    trace,
                    observed_language: outcome.lang,
                    kind: if rule == Some("abbreviation") {
                        FixKind::Abbreviation
                    } else {
                        kind
                    },
                    rule,
                    details,
                    deferred_layout,
                }),
                Some(retry),
            );
            return;
        }

        *lock_forgiving(&self.control.last_check) = Some(if abstain.is_some() {
            AutomaticCheck::Ambiguous
        } else {
            AutomaticCheck::Kept
        });
        if let Some(lang) = outcome.lang {
            st.history.push(lang);
        }
        if !st.practice && st.mode == crate::config::AppMode::Full {
            if let Some(abstain) = abstain {
                crate::personal::record_abstain(abstain);
            }
            if let Some(lang) = outcome.lang {
                crate::personal::record_word(&reading::<P>(&keys, lang));
            }
            // Phrase context describes the visible text, even for words whose
            // keystrokes happen to be valid in both languages (for example "my").
            if let Some(lang) = current_layout {
                let word = reading::<P>(&keys, lang);
                st.retain_phrase_word(&word);
                if let Some(from) = retyped_from {
                    if let Some(to) = retype_reading::<P>(&keys, lang) {
                        crate::dictionary::learn_retyped_spelling(
                            &from,
                            &to,
                            lang,
                            self.en_dict,
                            self.he_dict,
                        );
                    }
                }
            } else {
                st.phrase.clear();
            }
        }
        if P::is_line_break(key) {
            st.phrase.clear();
        }

        if !following.is_empty() {
            return;
        }

        if let Some(word) = (!st.practice)
            .then(|| {
                declined_by_list(
                    &keys,
                    |t: Typed<P::Key>| P::english_char(t.key, t.shift),
                    hebrew_char::<P>,
                    |t: Typed<P::Key>| t.shift,
                    current_layout,
                )
            })
            .flatten()
        {
            // Nothing happened to this word, and the only reason is that the
            // user has it listed. Keep it available for explicit conversion.
            st.last_action = Some(LastAction::Skipped(LastSkip {
                keys: keys.to_vec(),
                terminator: Some(key),
                trailing_spaces: Vec::new(),
                layout: current_layout,
                word,
            }));
        }
        if st.last_action.is_none() {
            st.last_action = Some(LastAction::Unchanged {
                keys,
                terminator: Some(key),
                trailing_spaces: Vec::new(),
                layout: current_layout,
            });
        }
        st.keys.clear();
    }

    pub(super) fn request_suggestion<'a>(
        self: &'a Arc<Self>,
        st: MutexGuard<'a, AppState<P>>,
        correction: bool,
    ) {
        if !self.control.is_enabled() {
            return;
        }
        let (mut st, focus) = {
            // Bare rapid taps may change event revision while focus is queried.
            // Text/cursor changes cancel this worker through generation instead.
            let generation = st.generation;
            let text_presses = st.text_presses;
            drop(st);
            let (focus, mode) = self.read_focus();
            let mut st = self.lock();
            if st.generation != generation || st.text_presses != text_presses {
                return;
            }
            if mode.is_none_or(|mode| mode == crate::config::AppMode::Off || mode != st.mode) {
                st.invalidate_text();
                return;
            }
            (st, focus)
        };
        if (P::requires_focus() && st.focus.is_none()) || st.focus != focus {
            st.invalidate_text();
            return;
        }
        if st.is_replacing || P::input_replay_pending(&self.injector) {
            if !st.selection_replacing {
                if st.suggestion_requests.len() == MAX_SUGGESTION_REQUESTS {
                    st.suggestion_requests.pop_back();
                }
                st.suggestion_requests.push_front(correction);
            }
            return;
        }
        self.suggestion_tap(st, correction, false);
    }

    pub(super) fn accept_preview<'a>(self: &'a Arc<Self>, mut st: MutexGuard<'a, AppState<P>>) {
        st.suggestion_requests.clear();
        if st.suggestion_worker {
            // A lookup already in flight must not advance the choice as it is accepted.
            st.generation = st.generation.wrapping_add(1);
        }
        P::hide_preview();
        let Some((mut st, focus)) = self.refresh_focus(st) else {
            return;
        };
        if st.focus != focus || !self.control.is_enabled() {
            st.invalidate_text();
            return;
        }
        if let Some(cycle) = st.cycle.as_mut().filter(|cycle| cycle.preview) {
            let Some(index) = cycle.shown_index.take() else {
                st.cycle = None;
                return;
            };
            cycle.index = index;
            let correction = cycle.correction;
            self.suggestion_tap(st, correction, true);
        } else {
            st.cycle = None;
        }
    }

    // A spelling request can also be a typo in the other layout. Reuse the
    // ordinary confidence and punctuation rules, without switching anything
    // until the user actually chooses the offer. Never offer a partial suffix.
    fn other_layout_repair(
        &self,
        keys: &[Typed<P::Key>],
        lang: Language,
        context: Option<&crate::complete::PhraseContext>,
    ) -> Option<String> {
        let outcome = crate::personal::without_personalization(|| {
            check_and_correct_in_context(
                keys,
                |t| P::english_char(t.key, t.shift),
                hebrew_char::<P>,
                |t| t.shift,
                crate::dictionary::Run::default(),
                self.en_dict,
                self.he_dict,
                Some(lang),
                false,
                context,
                |_| crate::layout::LayoutSwitch::Switched,
            )
        });
        match outcome.fix? {
            Fix::Layout {
                start: 0,
                text,
                lang: target,
            }
            | Fix::LayoutSpelling { text, lang: target }
                if target == lang.other() && P::retype_completion(&text, target).is_some() =>
            {
                Some(text)
            }
            _ => None,
        }
    }

    /// Completion and explicit correction share cycling and undo, but search
    /// separately so an exact completion cannot hide spelling alternatives.
    fn suggestion_tap<'a>(
        self: &'a Arc<Self>,
        mut st: MutexGuard<'a, AppState<P>>,
        correction: bool,
        accept: bool,
    ) {
        if !matches!(
            st.mode,
            crate::config::AppMode::Full | crate::config::AppMode::ManualOnly
        ) {
            st.cycle = None;
            return;
        }
        if !correction && !crate::config::Config::global().complete_enabled {
            if !st.cycle.as_ref().is_some_and(|cycle| cycle.correction) {
                st.cycle = None;
            }
            return;
        }
        let generation = st.generation;
        drop(st);
        let active_lang = P::current_layout();
        st = self.lock();
        // Repeated taps may arrive while the query is in flight. Text changes
        // already cancel the suggestion generation.
        if st.generation != generation || st.is_replacing {
            return;
        }
        let Some(active_lang) = active_lang else {
            // A failed acceptance has already hidden the strip. Keep the
            // original prefix, but never accept a hidden choice on retry.
            if accept {
                st.cycle = None;
            }
            return;
        };
        if st
            .cycle
            .as_ref()
            .is_some_and(|cycle| cycle.lang != active_lang)
        {
            st.invalidate_text();
            return;
        }
        // A word boundary clears the typing buffer, not the tracked word at
        // the cursor. Explicit requests may reconsider that word and its layout.
        let (source_keys, separators, lang) = if !st.keys.is_empty() {
            (st.keys.to_vec(), Vec::new(), active_lang)
        } else if matches!(&st.last_action, Some(LastAction::Fixed(fix))
            if fix.suffix.chars().any(|ch| ch != ' '))
        {
            // Undo may still refer to an earlier correction; suggestions follow the caret.
            let Some(tail) = &st.deletion_tail else {
                return;
            };
            let text = reading::<P>(tail, active_lang);
            let Some(LastAction::Fixed(fix)) = &st.last_action else {
                unreachable!();
            };
            if text.is_empty() || !fix.suffix.ends_with(&text) {
                return;
            }
            let end = tail
                .iter()
                .rposition(|typed| !P::is_terminator(typed.key))
                .map_or(0, |index| index + 1);
            (tail[..end].to_vec(), tail[end..].to_vec(), active_lang)
        } else {
            // Undo consumes the action. Only an explicit suggestion may reuse the restored word.
            let restored = match st.spelling_edit {
                Some(SpellingEdit::Restored(layout))
                    if st.last_action.is_none() && !st.no_fix && layout == active_lang =>
                {
                    st.deletion_tail
                        .as_deref()
                        .and_then(|tail| LastAction::<P>::from_finished_tail(tail, Some(layout)))
                }
                _ => None,
            };
            let action = st.last_action.as_ref().or(restored.as_ref());
            let (keys, terminator, spaces, layout) = match action {
                Some(LastAction::Fixed(fix)) => (
                    fix.visible.as_slice(),
                    fix.terminator,
                    &fix.trailing_spaces,
                    Some(fix.visible_layout),
                ),
                Some(LastAction::Skipped(skip)) => (
                    skip.keys.as_slice(),
                    skip.terminator,
                    &skip.trailing_spaces,
                    skip.layout,
                ),
                Some(LastAction::Unchanged {
                    keys,
                    terminator,
                    trailing_spaces,
                    layout,
                }) => (keys.as_slice(), *terminator, trailing_spaces, *layout),
                _ => return,
            };
            let mut separators = Vec::with_capacity(spaces.len() + 1);
            if let Some(key) = terminator {
                separators.push(Typed { key, shift: false });
            }
            separators.extend_from_slice(spaces);
            (keys.to_vec(), separators, layout.unwrap_or(active_lang))
        };
        // Passive cycling never touches the document. Avoid cloning the entire
        // candidate list and undo history for a replacement that cannot run.
        let retry = (accept || !P::preview_alternatives())
            .then(|| RetryContext::capture(&st, Some(active_lang)));
        let switched = if st
            .cycle
            .as_ref()
            .is_some_and(|cycle| cycle.correction != correction)
        {
            st.cycle.take()
        } else {
            None
        };
        let shown_index = st.cycle.as_ref().and_then(|cycle| cycle.shown_index);
        let current = match switched.as_ref().or(st.cycle.as_ref()) {
            Some(cycle) if !cycle.preview => cycle
                .candidates
                .get(cycle.index)
                .cloned()
                .unwrap_or_else(|| reading::<P>(&cycle.typed, cycle.original_lang)),
            _ => reading::<P>(&source_keys, lang),
        };
        let (
            typed,
            candidates,
            candidate_langs,
            index,
            resume_index,
            erase,
            original_lang,
            trailing_spaces,
        ) = match st.cycle.take() {
            Some(mut cycle) => {
                if !accept {
                    cycle.advance();
                }
                (
                    cycle.typed,
                    cycle.candidates,
                    cycle.candidate_langs,
                    cycle.index,
                    cycle.resume_index,
                    cycle.on_screen,
                    cycle.original_lang,
                    cycle.trailing_spaces,
                )
            }
            None => {
                if source_keys.is_empty() {
                    st.cycle = switched;
                    return;
                }
                let visible = reading::<P>(&source_keys, lang);
                let (frame_start, frame_end) =
                    crate::dictionary::frame_bounds_for_layout(&visible, lang);
                let framed_keys: Vec<_> = source_keys
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(index, typed)| (typed, index < frame_start || index >= frame_end))
                    .collect();
                let candidate_char = |(typed, wrapper): (Typed<P::Key>, bool), candidate_lang| {
                    match if wrapper { lang } else { candidate_lang } {
                        Language::English => P::english_char(typed.key, typed.shift),
                        Language::Hebrew => (!typed.shift
                            || P::english_char_plain(typed.key)
                                .is_some_and(|c| !c.is_ascii_alphabetic()))
                        .then(|| hebrew_char::<P>(typed))
                        .flatten(),
                    }
                };
                // Candidate search can be expensive. Snapshot bounded context so
                // capture can keep canceling/replaying input without waiting for it.
                let generation = st.generation;
                let manual_only = st.mode == crate::config::AppMode::ManualOnly;
                let phrase = (!st.practice && !manual_only).then(|| st.phrase.clone());
                drop(st);
                let offers = |candidate_lang| {
                    let candidates = if correction {
                        correction_candidates
                    } else {
                        all_completion_candidates
                    };
                    let search = || {
                        candidates(
                            &framed_keys,
                            |typed| candidate_char(typed, candidate_lang),
                            |(typed, _): (Typed<P::Key>, bool)| typed.shift,
                            if candidate_lang == Language::English {
                                self.en_dict
                            } else {
                                self.he_dict
                            },
                            Some(candidate_lang),
                            phrase.as_ref(),
                        )
                    };
                    if manual_only {
                        crate::personal::without_personalization(search)
                    } else {
                        search()
                    }
                };
                let typeable_offers = |lang| {
                    offers(lang)
                        .into_iter()
                        .filter(|word| P::retype_completion(word, lang).is_some())
                        .collect::<Vec<_>>()
                };
                let mut candidates = typeable_offers(lang);
                let prefix = visible.to_lowercase();
                let dict = if lang == Language::English {
                    self.en_dict
                } else {
                    self.he_dict
                };
                let strong = dict.contains(&prefix)
                    || crate::dictionary::completion_abbreviation(&prefix, lang).is_some_and(
                        |(key, expansion)| {
                            let text = format!(
                                "{}{expansion}{}",
                                &prefix[..key.start],
                                &prefix[key.end..]
                            );
                            P::retype_completion(&text, lang).is_some()
                        },
                    )
                    || candidates.iter().any(|word| {
                        crate::dictionary::completion_matches_prefix(&prefix, &word.to_lowercase())
                    });
                let mut candidate_langs = vec![lang; candidates.len()];
                if correction && !strong {
                    if let Some(repair) =
                        self.other_layout_repair(&source_keys, lang, phrase.as_ref())
                    {
                        // A confident whole-word repair outranks speculative
                        // alternatives. Keep all local spellings reachable.
                        candidates.insert(0, repair);
                        candidate_langs.insert(0, lang.other());
                    }
                } else if !correction {
                    let alternate_prefix: String = framed_keys
                        .iter()
                        .copied()
                        .filter_map(|typed| candidate_char(typed, lang.other()))
                        .collect();
                    let alternate_prefix = alternate_prefix.to_lowercase();
                    // Shared identifiers can be typed in either layout.
                    // Offer the visible text once, using the active layout.
                    let local: HashSet<_> = candidates.iter().map(String::as_str).collect();
                    let alternate: Vec<_> = typeable_offers(lang.other())
                        .into_iter()
                        .filter(|word| {
                            !local.contains(word.as_str())
                                && crate::dictionary::completion_matches_prefix(
                                    &alternate_prefix,
                                    &word.to_lowercase(),
                                )
                        })
                        .collect();
                    if !alternate_prefix.is_empty() && !alternate.is_empty() {
                        let alternate_langs = vec![lang.other(); alternate.len()];
                        if strong {
                            candidates.extend(alternate);
                            candidate_langs.extend(alternate_langs);
                        } else {
                            let mut combined = alternate;
                            combined.extend(candidates);
                            candidates = combined;
                            let mut combined_langs = alternate_langs;
                            combined_langs.extend(candidate_langs);
                            candidate_langs = combined_langs;
                        }
                    }
                }
                st = self.lock();
                if st.generation != generation || st.is_replacing {
                    return;
                }
                if candidates.is_empty() {
                    st.cycle = switched;
                    return;
                }
                // Switching gestures keeps the first typed text as the cycle's undo target.
                let (typed, erase, original_lang, trailing_spaces) =
                    if let Some(previous) = &switched {
                        let tail = visible;
                        let head = current.strip_suffix(&tail).unwrap_or_default();
                        candidates = candidates
                            .into_iter()
                            .map(|word| format!("{head}{word}"))
                            .collect();
                        (
                            previous.typed.clone(),
                            previous.on_screen,
                            previous.original_lang,
                            previous.trailing_spaces.clone(),
                        )
                    } else {
                        (source_keys.clone(), source_keys.len(), lang, separators)
                    };
                (
                    typed,
                    candidates,
                    candidate_langs,
                    0,
                    0,
                    erase,
                    original_lang,
                    trailing_spaces,
                )
            }
        };

        let Some(mut retry) = retry else {
            let generation = st.generation;
            let mut cycle = Cycle {
                preview: true,
                shown_index,
                typed,
                trailing_spaces,
                candidates,
                candidate_langs,
                index,
                resume_index,
                on_screen: erase,
                lang: active_lang,
                original_lang,
                correction,
            };
            // A burst during lookup should display its final choice once. A
            // different gesture starts a new search and must stay in order.
            while st.suggestion_requests.front() == Some(&correction) {
                st.suggestion_requests.pop_front();
                cycle.advance();
            }
            let choices = super::Preview::new(
                &cycle.candidates,
                reading::<P>(&cycle.typed, original_lang),
                cycle.index,
                cycle.resume_index,
            );
            st.cycle = Some(cycle);
            drop(st);
            P::show_preview(Arc::clone(self), generation, choices, shown_index.is_some());
            return;
        };
        // A finished word replayed behind an earlier correction may still
        // have a Space-triggered check waiting behind this explicit choice.
        // Match its first separator by position, even for repeated words.
        // Merely displaying a preview above must leave that check available.
        if !trailing_spaces.is_empty() {
            let boundary = st
                .text_presses
                .wrapping_sub((trailing_spaces.len() - 1) as u64);
            st.word_checks
                .retain(|check| check.text_presses != boundary);
        }
        if accept && index >= candidates.len() {
            // Choosing the original is not an edit, undo, exception or learning event.
            if !st.keys.is_empty() {
                st.no_fix = true;
            }
            P::hide_preview();
            return;
        }

        // Past the end of the list is the user's own text, taken from the keys
        // they pressed rather than from a candidate — the odd irreproducible
        // capitalisation (`sHiFtY`) survives that way.
        let back_to_typed = index >= candidates.len();
        let target_lang = if back_to_typed {
            original_lang
        } else {
            candidate_langs[index]
        };
        let retype = if back_to_typed {
            P::retype_original(&typed, original_lang)
        } else {
            // An untypeable candidate is dropped rather than injected in half;
            // the cycle carries on to the next tap.
            match P::retype_completion(&candidates[index], target_lang) {
                Some(r) => r,
                None => {
                    st.cycle = switched;
                    return;
                }
            }
        };

        // The counter tracks words changed, not taps: cycling from one guess to
        // the next is still the one fix, and landing back on what the user
        // typed is none at all.
        let was = reading::<P>(&typed, original_lang);
        let commit = if back_to_typed {
            Some(Commit::Undo {
                restored: None,
                suppress: None,
                layout: (active_lang != target_lang).then_some(target_lang),
                rule: None,
                learning_pair: None,
            })
        } else {
            let first_page = candidates
                .iter()
                .take(crate::complete::MAX_CANDIDATES)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            Some(Commit::Fix {
                from: was.clone(),
                to: candidates[index].clone(),
                trace: None,
                observed_language: None,
                kind: FixKind::Complete,
                rule: None,
                details: if correction && target_lang != original_lang {
                    "The other keyboard layout yielded a confident whole-word repair. Local spelling alternatives follow it when available.".into()
                } else if correction {
                    format!("Requested spelling alternatives. Choices in order: {first_page}. Automatic spelling protections remain unchanged.")
                } else {
                    format!("Requested completion. First page: {first_page}. {} choices remain reachable across pages.\nRanking balances frequency, a bounded letters-saved benefit, context, and prefix-edit penalties. Configured abbreviations take priority.", candidates.len())
                },
                deferred_layout: (active_lang != target_lang).then_some(target_lang),
            })
        };

        // The buffer has to end up holding what is on screen, or the next Space
        // would check a word the user is no longer looking at.
        let visible = if back_to_typed {
            typed.clone()
        } else {
            P::buffer_after(&retype, target_lang)
        };
        let keep = if trailing_spaces.is_empty() {
            visible.clone()
        } else {
            Vec::new()
        };
        let target = if back_to_typed {
            &was
        } else {
            &candidates[index]
        };
        let on_screen = P::retype_len(&retype);
        let mut retype = retype;
        P::append_retype(
            &mut retype,
            P::retype_original(&trailing_spaces, target_lang),
        );
        // A completion can be taken back with the undo gesture too — except
        // when it has just handed back the user's own text, which is nothing to
        // undo.
        let undo = (!back_to_typed).then(|| LastFix {
            native_position: None,
            history: None,
            require_readback: false,
            expected: format!(
                "{}{}",
                target,
                reading::<P>(
                    &trailing_spaces.iter().take(1).copied().collect::<Vec<_>>(),
                    target_lang
                )
            ),
            visible,
            visible_layout: target_lang,
            manual_conversion: false,
            on_screen: on_screen + usize::from(!trailing_spaces.is_empty()),
            restore: typed.clone(),
            restore_layout: original_lang,
            trailing_spaces: trailing_spaces.iter().skip(1).copied().collect(),
            terminator: trailing_spaces.first().map(|typed| typed.key),
            layout: (target_lang != original_lang).then_some(original_lang),
            keep: if trailing_spaces.is_empty() {
                typed.clone()
            } else {
                Vec::new()
            },
            learning_pair: self.completion_correction(
                &was,
                target,
                original_lang,
                target_lang,
                correction,
            ),
            suppress: undo_word(&was, original_lang),
            rule: None,
            suffix: reading::<P>(
                &trailing_spaces.iter().skip(1).copied().collect::<Vec<_>>(),
                target_lang,
            ),
        });

        if switched.is_some() {
            retry.finish_completion_on_commit = true;
            st.pending_learning = None;
        }
        retry.clear_context_on_commit |= !trailing_spaces.is_empty();
        st.cycle = Some(Cycle {
            preview: false,
            shown_index: None,
            typed,
            trailing_spaces: trailing_spaces.clone(),
            candidates,
            candidate_langs,
            index,
            resume_index,
            on_screen,
            lang: active_lang,
            original_lang,
            correction,
        });
        // The gesture types nothing. Match the whole visible word and replay only
        // the separators we already tracked at this cursor.
        self.start_replacement(
            st,
            Plan {
                expected: format!("{}{}", current, reading::<P>(&trailing_spaces, active_lang)),
                erase: erase + trailing_spaces.len(),
                retype,
                terminator: None,
                verify: None,
            },
            keep,
            undo,
            commit,
            Some(retry),
        );
    }

    /// Undo normal corrections; only repeat conversions explicitly requested by the user.
    pub(super) fn double_tap_fixed(
        self: &Arc<Self>,
        st: MutexGuard<'_, AppState<P>>,
        fix: LastFix<P>,
        retry: RetryContext<P>,
    ) {
        if !fix.converts_on_double_tap() {
            self.undo_fix(st, fix, retry);
        } else {
            self.manual_correct(
                st,
                fix.visible,
                fix.terminator,
                fix.trailing_spaces,
                fix.visible_layout,
                retry,
            );
        }
    }

    /// Explicit intent overrides dictionary, frequency, and saved-word guards.
    pub(super) fn manual_correct(
        self: &Arc<Self>,
        mut st: MutexGuard<'_, AppState<P>>,
        keys: Vec<Typed<P::Key>>,
        terminator: Option<P::Key>,
        trailing_spaces: Vec<Typed<P::Key>>,
        layout: Language,
        mut retry: RetryContext<P>,
    ) {
        retry.layout = Some(layout);
        retry.clear_context_on_commit = true;
        retry.finish_completion_on_commit = true;
        st.cycle = None;
        st.pending_learning = None;
        let text = reading::<P>(&keys, layout.other());
        if keys.is_empty() || text.chars().count() != keys.len() {
            return;
        }
        let deferred_layout = Some(layout.other());
        let fix = Some(Fix::Layout {
            start: 0,
            text,
            lang: layout.other(),
        });
        let note = fix.as_ref().map(|fix| note_of::<P>(&keys, fix));
        let source = reading::<P>(&keys, layout);
        let Some(mut rep) = replacement::<P>(&keys, fix) else {
            return;
        };
        let mut undo = undo_of::<P>(&keys, &rep, terminator);
        // Asking for a conversion is not training a word exception.
        undo.suppress = None;
        undo.manual_conversion = true;
        if terminator.is_none() && trailing_spaces.is_empty() {
            undo.keep = keys;
        }
        undo.suffix = reading::<P>(&trailing_spaces, rep.target_layout);
        undo.trailing_spaces = trailing_spaces;
        let mut separators = Vec::with_capacity(undo.trailing_spaces.len() + 1);
        if let Some(key) = terminator {
            separators.push(Typed { key, shift: false });
        }
        separators.extend_from_slice(&undo.trailing_spaces);
        P::append_retype(
            &mut rep.retype,
            P::retype_original(&separators, rep.target_layout),
        );
        st.keys.clear();
        st.no_fix = separators.is_empty();
        self.start_replacement(
            st,
            Plan {
                expected: format!("{}{}", source.chars().skip(source.chars().count() - rep.erase).collect::<String>(), reading::<P>(&separators, layout)),
                erase: rep.erase + separators.len(),
                retype: rep.retype,
                terminator: None,
                verify: None,
            },
            Vec::new(),
            Some(undo),
            note.map(|(from, to, kind)| Commit::Fix {
                from,
                to,
                trace: None,
                observed_language: None,
                kind,
                rule: None,
                details: "Manual layout conversion requested by the shortcut. Dictionary and spelling confidence checks do not apply.".into(),
                deferred_layout,
            }),
            Some(retry),
        );
    }

    /// Put back what the user typed before the correction on screen replaced it.
    ///
    /// Everything the user typed after the correction landed is carried along
    /// verbatim: the correction is erased along with that suffix and the
    /// original text, the suffix included, is put back in its place. When
    /// the suffix contains more than spaces, the edit only happens if text before the
    /// caret still matches exactly — see the `verify` contract on
    /// [`super::Plan`].
    pub(super) fn undo_fix<'a>(
        self: &'a Arc<Self>,
        st: MutexGuard<'a, AppState<P>>,
        fix: LastFix<P>,
        mut retry: RetryContext<P>,
    ) {
        let Some((mut st, layout)) = self.refresh_layout(st) else {
            return;
        };
        let Some(layout) = layout else {
            st.last_action = Some(LastAction::Fixed(fix));
            return;
        };
        retry.layout = Some(layout);
        retry.clear_context_on_commit = true;
        retry.finish_completion_on_commit = true;
        st.cycle = None;
        let suffix = fix.suffix.clone();
        let suffix_chars = suffix.chars().count();
        let extended = suffix.chars().any(|ch| ch != ' ');
        // If the user switched layouts since the fix, physical replay can
        // corrupt the original. Verify using the layout of new buffered keys.
        let verify =
            (extended || fix.require_readback || layout != fix.visible_layout).then_some(layout);
        let mut restore = fix.restore.clone();
        if let Some(key) = fix.terminator {
            restore.push(Typed { key, shift: false });
        }
        let erase = fix.on_screen + suffix_chars;
        let expected = format!("{}{}", fix.expected, suffix);
        let mut retype = P::retype_original(&restore, fix.restore_layout);
        let appended = if suffix.is_empty() {
            Some(())
        } else if verify.is_some() {
            P::append_verified_text(&mut retype, &suffix)
        } else {
            P::retype_completion(&suffix, fix.visible_layout)
                .map(|tail| P::append_retype(&mut retype, tail))
        };
        if appended.is_none() {
            st.last_action = Some(LastAction::Fixed(fix));
            return;
        }
        if let Some(space) = fix
            .terminator
            .filter(|_| !extended && fix.restore_layout == layout && fix.is_automatic_spelling())
        {
            // The original word and its spaces remain editable after Undo.
            restore.resize(
                restore.len() + suffix_chars,
                Typed {
                    key: space,
                    shift: false,
                },
            );
            st.preserved_word_tail = Some(restore);
        }
        let different_layout = fix.restore_layout != fix.layout.unwrap_or(layout);
        let keep = if extended
            && fix.terminator.is_some()
            && !different_layout
            && fix.layout.is_none()
            && fix.visible_layout == layout
            && !st.no_fix
        {
            // The current word is after the edit and still uses the same keyboard.
            st.keys.to_vec()
        } else if extended || (different_layout && !fix.keep.is_empty()) {
            // Keep only keys that describe the full word in the active layout.
            // A trailing Space already establishes a safe boundary for fresh typing.
            st.keys.clear();
            st.no_fix = !suffix.ends_with(' ');
            Vec::new()
        } else {
            fix.keep
        };
        self.start_replacement(
            st,
            Plan {
                expected,
                erase,
                retype,
                terminator: None,
                verify,
            },
            keep,
            // Undoing an undo would be a redo, which is a different gesture.
            None,
            Some(Commit::Undo {
                restored: Some(reading::<P>(&fix.restore, fix.restore_layout)),
                suppress: fix.suppress,
                layout: fix.layout,
                rule: fix.rule,
                learning_pair: fix.learning_pair,
            }),
            Some(retry),
        );
    }
}

/// What a [`Fix`] turns into for the injection thread.
pub(super) struct Replacement<P: Platform> {
    pub(super) text: String,
    /// How many of the characters the user typed have to be erased.
    pub(super) erase: usize,
    /// What to put in their place.
    pub(super) retype: P::Retype,
    /// The layout that was live before the fix, when the fix changed it — what
    /// undo has to switch back to.
    pub(super) previous_layout: Option<Language>,
    pub(super) target_layout: Language,
    /// Start of the original word for undo learning, before prefix trimming.
    pub(super) original_start: usize,
}

/// Turn a [`Fix`] into what the injection thread needs.
///
/// Anything before a layout fix's `start` is a previously-typed word that the
/// user concatenated by forgetting a space, and is left intact.
pub(super) fn replacement<P: Platform>(
    keys: &[Typed<P::Key>],
    fix: Option<Fix>,
) -> Option<Replacement<P>> {
    match fix? {
        Fix::Layout { start, text, lang } => Some(Replacement {
            erase: keys.len() - start,
            retype: P::retype_completion(&text, lang)?,
            text,
            previous_layout: Some(lang.other()),
            target_layout: lang,
            original_start: start,
        }),
        Fix::Suffix {
            text,
            lang,
            previous_layout,
            ..
        } => Some(Replacement {
            erase: keys.len(),
            retype: P::retype_completion(&text, lang)?,
            text,
            previous_layout,
            target_layout: lang,
            original_start: 0,
        }),
        Fix::LayoutSpelling { text, lang } => Some(Replacement {
            erase: keys.len(),
            retype: P::retype_completion(&text, lang)?,
            text,
            previous_layout: Some(lang.other()),
            target_layout: lang,
            original_start: 0,
        }),
        // Match the whole word: a shared suffix can also match a host's own correction.
        Fix::Spelling { text, lang } => Some(Replacement {
            erase: keys.len(),
            retype: P::retype_completion(&text, lang)?,
            text,
            previous_layout: None,
            target_layout: lang,
            original_start: 0,
        }),
    }
}

/// Everything needed to take `rep` back again, built from the keys it is about
/// to replace.
pub(super) fn undo_of<P: Platform>(
    keys: &[Typed<P::Key>],
    rep: &Replacement<P>,
    terminator: Option<P::Key>,
) -> LastFix<P> {
    let original = &keys[keys.len() - rep.erase..];
    let was = rep.previous_layout.unwrap_or(rep.target_layout);
    let prefix = &keys[..keys.len() - rep.erase];
    let visible = if prefix.is_empty() {
        P::buffer_after(&rep.retype, rep.target_layout)
    } else {
        // Untouched punctuation can occupy different keys in the new layout.
        let text = format!("{}{}", reading::<P>(prefix, was), rep.text);
        P::retype_completion(&text, rep.target_layout)
            .map(|retype| P::buffer_after(&retype, rep.target_layout))
            .unwrap_or_default()
    };
    LastFix {
        native_position: None,
        history: None,
        require_readback: false,
        expected: format!(
            "{}{}",
            rep.text,
            reading::<P>(
                &terminator
                    .into_iter()
                    .map(|key| Typed { key, shift: false })
                    .collect::<Vec<_>>(),
                rep.target_layout
            )
        ),
        visible,
        manual_conversion: false,
        visible_layout: rep.target_layout,
        // Everything injected is one character per key, plus the terminator
        // that rides along after it.
        on_screen: P::retype_len(&rep.retype) + usize::from(terminator.is_some()),
        restore: original.to_vec(),
        restore_layout: was,
        trailing_spaces: Vec::new(),
        terminator,
        layout: rep.previous_layout,
        // The terminator has already finished this word, so nothing carries
        // over into the buffer.
        keep: Vec::new(),
        suppress: undo_word(&reading::<P>(&keys[rep.original_start..], was), was),
        rule: None,
        learning_pair: None,
        suffix: String::new(),
    }
}

/// The pair of words the recent-corrections history shows for `fix`, and which
/// pipeline produced it.
///
/// The "before" side is what was on screen, which is not the same reading in
/// each case: layout-based fixes have already switched to `lang`, so what the
/// user was looking at is the *other* layout's reading, while a spelling fix or
/// an expansion stays in the original layout.
pub(super) fn note_of<P: Platform>(keys: &[Typed<P::Key>], fix: &Fix) -> (String, String, FixKind) {
    match fix {
        Fix::Layout { start, text, lang } => (
            reading::<P>(&keys[*start..], lang.other()),
            text.clone(),
            FixKind::Layout,
        ),
        Fix::Suffix {
            text,
            lang,
            previous_layout,
            kind,
        } => (
            reading::<P>(keys, previous_layout.unwrap_or(*lang)),
            text.clone(),
            *kind,
        ),
        Fix::LayoutSpelling { text, lang } => (
            reading::<P>(keys, lang.other()),
            text.clone(),
            FixKind::LayoutSpelling,
        ),
        Fix::Spelling { text, lang } => {
            (reading::<P>(keys, *lang), text.clone(), FixKind::Spelling)
        }
    }
}
