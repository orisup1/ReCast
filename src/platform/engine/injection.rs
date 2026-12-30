//! Replacement workers, guarded injection, replay, and retry context.

use super::word_buffer::{
    KeySnapshot, PendingLearning, SpellingEdit, MAX_UNDO_SPACES, MAX_UNDO_SUFFIX,
};
use super::{
    reading, AppState, Cycle, Engine, LastAction, LastFix, LastSkip, Platform, Typed,
    MAX_SELECTION_BYTES,
};
use crate::types::{lock_forgiving, AutomaticCheck, FixKind, Language, ReplaceGuard};
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

/// Restore tracked text only when a rewrite failed before injection started.
pub(super) struct RetryContext<P: Platform> {
    pub(super) layout: Option<Language>,
    pub(super) finish_completion_on_commit: bool,
    pub(super) clear_context_on_commit: bool,
    pub(super) keys: Vec<Typed<P::Key>>,
    pub(super) deletion_tail: Option<KeySnapshot<P::Key>>,
    pub(super) no_fix: bool,
    pub(super) last_action: Option<LastAction<P>>,
    pub(super) cycle: Option<Cycle<P>>,
    pub(super) pending_learning: Option<PendingLearning>,
}

impl<P: Platform> RetryContext<P> {
    pub(super) fn capture(st: &AppState<P>, layout: Option<Language>) -> Self {
        let last_action = st.last_action.as_ref().map(|action| match action {
            LastAction::Fixed(fix) => LastAction::Fixed(fix.clone()),
            LastAction::Selection { before, after } => LastAction::Selection {
                before: before.clone(),
                after: after.clone(),
            },
            LastAction::Skipped(skip) => LastAction::Skipped(LastSkip {
                keys: skip.keys.clone(),
                terminator: skip.terminator,
                trailing_spaces: skip.trailing_spaces.clone(),
                layout: skip.layout,
                word: skip.word.clone(),
            }),
            LastAction::Unchanged {
                keys,
                terminator,
                trailing_spaces,
                layout,
            } => LastAction::Unchanged {
                keys: keys.clone(),
                terminator: *terminator,
                trailing_spaces: trailing_spaces.clone(),
                layout: *layout,
            },
        });
        Self {
            layout,
            finish_completion_on_commit: false,
            clear_context_on_commit: false,
            keys: st.keys.to_vec(),
            deletion_tail: st.deletion_tail.clone(),
            no_fix: st.no_fix,
            last_action,
            cycle: st.cycle.clone(),
            pending_learning: st.pending_learning.clone(),
        }
    }
}

fn last_finished_word<P: Platform>(text: &[Typed<P::Key>]) -> Option<(usize, usize, usize)> {
    let end = text.iter().rposition(|typed| P::is_terminator(typed.key))?;
    let word_end = text[..=end]
        .iter()
        .rposition(|typed| !P::is_terminator(typed.key))?;
    let start = text[..word_end]
        .iter()
        .rposition(|typed| P::is_terminator(typed.key))
        .map_or(0, |index| index + 1);
    Some((start, word_end, end))
}

pub(super) enum Commit {
    Fix {
        from: String,
        to: String,
        kind: FixKind,
        rule: Option<&'static str>,
        observed_language: Option<Language>,
        trace: Option<super::trace::Trace>,
        details: String,
        deferred_layout: Option<Language>,
    },
    Undo {
        restored: Option<String>,
        suppress: Option<String>,
        layout: Option<Language>,
        rule: Option<&'static str>,
        learning_pair: Option<(String, String)>,
    },
}

/// What injection is being asked to do.
pub struct Plan<P: Platform> {
    /// Exact suffix being replaced, for native controls with inline autocomplete.
    pub expected: String,
    /// How many characters have to come off the screen, the terminator the user
    /// typed included.
    pub erase: usize,
    /// What goes in their place.
    pub retype: P::Retype,
    /// The key that ended the word, to press again afterwards. `None` for a
    /// completion, which is triggered by a key that types nothing and therefore
    /// has nothing to restore.
    pub terminator: Option<P::Key>,
    /// Require a native match of `expected` plus buffered typing read under
    /// this source layout. Preserve that typing verbatim in the same edit,
    /// even when undo changes the live layout. None allows keyboard fallback;
    /// backends without native verification must refuse Some rather than erase.
    pub verify: Option<Language>,
}

pub enum Injection<K> {
    /// The editor confirmed the expected replacement and caret.
    /// Optional absolute editor offset points to the full word, before prefix skipping.
    Verified(Vec<Typed<K>>, Option<isize>),
    /// The platform queued events whose final delivery could not be confirmed.
    #[cfg(any(test, not(target_os = "macos")))]
    Queued(Vec<Typed<K>>),
}

impl<P: Platform> Plan<P> {
    /// Only a verified native edit can preserve letters across a layout change.
    pub fn preserves_buffered_layout(
        &self,
        buffered: &[Typed<P::Key>],
        source: Option<Language>,
        target: Option<Language>,
    ) -> bool {
        self.verify.is_some()
            || target.is_none_or(|target| {
                source == Some(target)
                    || buffered
                        .iter()
                        .all(|typed| P::is_terminator(typed.key) && !P::is_line_break(typed.key))
            })
    }
}

impl<P: Platform> AppState<P> {
    /// Resolve a delivered suggestion just as ordinary typing would. An
    /// unfinished offer stays pending until the next key. Returns true if
    /// buffered typing already confirmed it and established phrase context.
    fn commit_offer(&mut self, undo: Option<&LastFix<P>>, buffered: &[Typed<P::Key>]) -> bool {
        let Some(cycle) = &self.cycle else {
            return false;
        };
        let finished = !cycle.trailing_spaces.is_empty();
        let candidate = cycle.candidates.get(cycle.index);
        if !self.practice && crate::config::Config::global().rule_stats_enabled {
            use crate::personal::{record_use, UseEvent};
            if self.completion_use.is_some() {
                record_use(UseEvent::CycleTap);
                self.completion_use = Some(false);
            } else if candidate.is_some() {
                record_use(UseEvent::Session);
                self.completion_use = Some(true);
            }
        }
        let Some(candidate) = candidate.cloned() else {
            self.finish_completion_use(false);
            return false;
        };
        let manual_pair = undo.and_then(|fix| fix.learning_pair.as_ref());
        let Some(first) = buffered.first() else {
            self.pending_learning = Some(PendingLearning {
                from: None,
                record_pair: false,
                to: candidate,
                phrase_boundary: false,
                manual_pair: manual_pair.cloned(),
            });
            return false;
        };
        if !finished && !P::is_terminator(first.key) {
            // The user continued editing the offered word.
            self.finish_completion_use(false);
            return false;
        }
        let chosen = if finished {
            candidate.as_str()
        } else {
            self.history.push(cycle.lang);
            candidate
                .rsplit(char::is_whitespace)
                .next()
                .unwrap_or_default()
        };
        self.accept_offer(chosen, manual_pair);
        true
    }

    /// Account for keys that reached the editor while the refused edit was waiting.
    fn recover_buffered_typing(&mut self, focus: Option<Arc<P::Focus>>, layout: Language) {
        let buffered = self.buffered_keys.to_vec();
        let mut text = self.keys.to_vec();
        let first_complete = !self.no_fix;
        let leading_spaces = buffered
            .iter()
            .take_while(|typed| P::is_terminator(typed.key))
            .count();
        let preserves_finished_word = text.is_empty() && leading_spaces == buffered.len();
        let accepted_offer = leading_spaces != 0
            && !text.is_empty()
            && self
                .pending_learning
                .as_ref()
                .is_some_and(|pending| pending.from.is_none());
        text.extend_from_slice(&buffered);
        self.recheck_replayed_words(
            &text,
            first_complete && !accepted_offer,
            focus,
            Some(layout),
        );

        if let Some((start, word_end, end)) = last_finished_word::<P>(&text) {
            self.deletion_tail = ((first_complete || start > 0)
                && word_end + 1 - start <= crate::types::MAX_WORD_KEYS
                && end - word_end <= MAX_UNDO_SPACES)
                .then(|| KeySnapshot::from_slice(&text[start..=end]));
        } else if preserves_finished_word {
            if let Some(tail) = &mut self.deletion_tail {
                if tail.len() + buffered.len() <= crate::types::MAX_WORD_KEYS + MAX_UNDO_SPACES {
                    tail.extend_from_slice(&buffered);
                } else {
                    self.deletion_tail = None;
                }
            }
        }
        if let Some(boundary) = text.iter().rposition(|typed| P::is_terminator(typed.key)) {
            text.drain(..=boundary);
            self.no_fix = false;
        }
        self.keys.replace_with(text.iter().copied());
        self.no_fix |= !text.is_empty() && self.keys.is_empty();

        match &mut self.last_action {
            Some(LastAction::Fixed(fix)) => {
                if leading_spaces != 0 && fix.suffix.chars().all(|ch| ch == ' ') {
                    fix.trailing_spaces
                        .extend_from_slice(&buffered[..leading_spaces]);
                    fix.keep.clear();
                }
                for typed in buffered {
                    self.push_fix_suffix_key(typed, Some(layout));
                }
            }
            Some(action) if preserves_finished_word => {
                if let Some(spaces) = action
                    .trailing_spaces_mut()
                    .filter(|spaces| spaces.len() + buffered.len() <= MAX_UNDO_SPACES)
                {
                    spaces.extend(buffered);
                } else {
                    self.last_action = None;
                }
            }
            _ => self.last_action = None,
        }
        if self.keys.is_empty() && !self.no_fix && self.last_action.is_none() {
            self.last_action = self
                .deletion_tail
                .as_deref()
                .and_then(|tail| LastAction::from_finished_tail(tail, Some(layout)));
        }
        self.cycle = None;
        self.pending_learning = None;
        self.finish_completion_use(accepted_offer);
    }

    /// Physical replay keys and modifiers must be up before a keycode batch.
    #[cfg(target_os = "linux")]
    pub(super) fn replay_keys_held(&self, keys: &[P::Key]) -> bool {
        keys.iter()
            .copied()
            .chain(self.buffered_keys.iter().map(|typed| typed.key))
            .any(|key| self.held_keys.contains(&key))
            || self
                .held_keys
                .iter()
                .any(|&key| P::is_modifier(key) && key != P::CAPS_LOCK)
    }
}

impl<P: Platform> Engine<P> {
    /// Wait for every key in `keys` to be physically up, or for `ceiling` to
    /// pass. A ceiling, not a cost: it returns the moment the last one lifts.
    ///
    /// There is no injecting a way out of this. A press injected while the
    /// physical key is still down never reaches the focused window — the OS
    /// already has that key down and discards the second press as a duplicate —
    /// and sending a *release* first does nothing at all, because key state is
    /// tracked per input device and this device never pressed the key. Only the
    /// user's own finger clears it, which leaves waiting as the only thing that
    /// works.
    #[cfg(target_os = "linux")]
    pub fn wait_for_release(&self, keys: &[P::Key], ceiling: Duration) {
        if keys.is_empty() {
            return;
        }
        let poll = crate::timing::injection().held_poll;
        let start = Instant::now();
        loop {
            let held = {
                let st = self.lock();
                keys.iter().any(|k| st.held_keys.contains(k))
            };
            if !held || !crate::timing::pause_for_poll(start, ceiling, poll) {
                return;
            }
        }
    }

    /// Drain an already-fetched input batch before freezing a replay suffix.
    /// This does not require physical keys to be released for native text edits.
    #[cfg(target_os = "linux")]
    pub fn wait_for_capture(&self, generation: u64, ceiling: Duration) -> bool {
        self.captured_state(generation, ceiling).is_some()
    }

    /// A press may release the state lock for focus I/O before updating its
    /// text tail. Workers must not treat that partial dispatch as stale text.
    pub(super) fn captured_state(
        &self,
        generation: u64,
        ceiling: Duration,
    ) -> Option<MutexGuard<'_, AppState<P>>> {
        let poll = crate::timing::injection().held_poll;
        let start = Instant::now();
        loop {
            let st = self.lock();
            if st.generation != generation {
                return None;
            }
            if !P::capture_pending(&self.injector) {
                return Some(st);
            }
            drop(st);
            if !crate::timing::pause_for_poll(start, ceiling, poll) {
                return None;
            }
        }
    }

    /// Snapshot the replay suffix only after replay keys and modifiers are up.
    /// The suffix can grow during a release wait, so inspect it together with
    /// held keys under one lock. A timeout must leave the visible text intact.
    #[cfg(target_os = "linux")]
    pub fn replay_snapshot(
        &self,
        keys: &[P::Key],
        generation: u64,
        ceiling: Duration,
    ) -> Option<Vec<Typed<P::Key>>> {
        let poll = crate::timing::injection().held_poll;
        let start = Instant::now();
        loop {
            let st = self.lock();
            if st.generation != generation {
                return None;
            }
            let held = st.replay_keys_held(keys);
            if !held && !P::capture_pending(&self.injector) {
                return Some(st.buffered_keys.to_vec());
            }
            drop(st);
            if !crate::timing::pause_for_poll(start, ceiling, poll) {
                return None;
            }
        }
    }

    /// Revalidate a Linux batch between writes, including physical input that
    /// arrived after its replay suffix was frozen. Focus queries run without
    /// holding either the typing-state lock or the injector lock.
    #[cfg(target_os = "linux")]
    pub fn replay_valid(
        &self,
        keys: &[P::Key],
        generation: u64,
        buffered: &[Typed<P::Key>],
    ) -> bool {
        if !self.replacement_valid(generation) {
            return false;
        }
        let st = self.lock();
        st.generation == generation
            && &*st.buffered_keys == buffered
            && !st.replay_keys_held(keys)
            && !P::capture_pending(&self.injector)
    }

    /// Last local check after blocking platform queries. Compare the actual
    /// keys, including shift state, without allocating a new snapshot.
    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    pub fn buffer_matches(&self, generation: u64, buffered: &[Typed<P::Key>]) -> bool {
        let st = self.lock();
        st.generation == generation
            && st.captures_replacement()
            && self.control.is_enabled()
            && &*st.buffered_keys == buffered
    }

    /// Keys the user managed to type while a correction was landing. Read while
    /// holding the lock and returned by value: the injected keystrokes re-enter
    /// the listener, which needs the same lock, so holding it across an
    /// injection is a deadlock.
    pub fn buffered(&self) -> Vec<Typed<P::Key>> {
        self.lock().buffered_keys.to_vec()
    }

    /// Called after waits and immediately before destructive injection.
    pub fn replacement_valid(&self, generation: u64) -> bool {
        self.replacement_focus(generation).is_some()
    }

    /// Backends that already have the edit target can verify it in the same focus read.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn replacement_valid_for(&self, generation: u64, target: &P::Focus) -> bool {
        self.validate_replacement(generation, Some(target))
            .flatten()
            .as_ref()
            == Some(target)
    }

    /// A validated replacement may have no native focus on backends that don't require it.
    pub fn replacement_focus(&self, generation: u64) -> Option<Option<P::Focus>> {
        self.validate_replacement(generation, None)
    }

    fn validate_replacement(
        &self,
        generation: u64,
        target: Option<&P::Focus>,
    ) -> Option<Option<P::Focus>> {
        let current_generation = self.lock().generation;
        if current_generation != generation
            || !self.control.is_enabled()
            || !P::replacement_allowed()
        {
            return None;
        }
        let (focus, mode) =
            self.check_focus(target.map_or_else(P::focus, P::focus_for_replacement));
        let completion_layout = self.lock().cycle.as_ref().map(|cycle| cycle.lang);
        let layout_matches = completion_layout.is_none_or(|lang| P::current_layout() == Some(lang));
        let st = self.lock();
        (layout_matches
            // Pause and disable can happen while the native queries block.
            && self.control.is_enabled()
            && mode.is_some_and(|mode| mode != crate::config::AppMode::Off && mode == st.mode)
            && st.generation == generation
            && st.focus == focus
            && (!P::requires_focus() || focus.is_some()))
        .then_some(focus)
    }

    // Native selection reads can block. Recheck cancellation after the
    // exact-text comparison without another round trip through accessibility.
    #[cfg(any(target_os = "macos", target_os = "windows", test))]
    pub(crate) fn selection_current(&self, generation: u64, focus: &P::Focus) -> bool {
        let st = self.lock();
        self.control.is_enabled() && st.generation == generation && st.focus.as_ref() == Some(focus)
    }

    pub(super) fn rescue_selection(
        self: &Arc<Self>,
        mut st: MutexGuard<'_, AppState<P>>,
        focus: P::Focus,
    ) {
        let generation = st.generation;
        st.retype = None;
        st.is_replacing = true;
        st.replacement_generation = generation;
        st.selection_replacing = true;
        drop(st);
        self.launch_replacement(generation, move |engine| {
            engine.replace_selection(focus, generation)
        });
    }

    fn launch_replacement(
        self: &Arc<Self>,
        generation: u64,
        edit: impl FnOnce(&Arc<Self>) + Send + 'static,
    ) {
        let engine = Arc::clone(self);
        if !super::launch(move || {
            edit(&engine);
            engine.resume_after_replacement();
        }) {
            // Capture was gated before dispatch. Release even if an intervening
            // click has already cancelled this edit and opened a new context.
            let mut st = self.lock();
            if st.generation == generation {
                st.invalidate_text();
            }
            ReplaceGuard::new(&self.state, P::injecting_flag(&self.injector)).finish(&mut st);
            drop(st);
            self.resume_after_replacement();
        }
    }

    fn replace_selection(&self, focus: P::Focus, generation: u64) {
        let _gate = ReplaceGuard::new(&self.state, P::injecting_flag(&self.injector));
        if !self.replacement_valid(generation) {
            return;
        }
        let Some(selected) = P::selection(&focus) else {
            return;
        };
        if selected.start < 0
            || selected.length <= 0
            || selected.start.checked_add(selected.length).is_none()
            || selected.text.is_empty()
            || selected.text.len() > MAX_SELECTION_BYTES
            || selected.text.contains('\0')
        {
            return;
        }
        let original = {
            let mut st = self.lock();
            if st.generation != generation {
                return;
            }
            match &st.last_action {
                Some(LastAction::Selection { before, after }) if *after == selected => {
                    Some(before.clone())
                }
                Some(LastAction::Selection { .. }) => {
                    st.last_action = None;
                    return;
                }
                _ => None,
            }
        };
        // Keep the exact undo text on transient native failures. Every
        // retry still has to match the converted selection before writing.
        let text = original.unwrap_or_else(|| {
            if crate::config::Config::global().smart_selection {
                crate::dictionary::rescue::convert(&selected.text)
            } else {
                crate::keymap::convert_selection(&selected.text)
            }
        });
        if text == selected.text
            || text.len() > MAX_SELECTION_BYTES
            || !self.replacement_valid(generation)
        {
            return;
        }
        let Some(after) = P::replace_selection(self, &focus, &selected, &text, generation) else {
            return;
        };
        // A selection write can succeed in the original editor while the
        // user is already in another field. Do not publish the old range.
        let still_here = self.validate_replacement(generation, Some(&focus)) == Some(Some(focus));
        let mut st = self.lock();
        if st.generation != generation {
            return;
        }
        if still_here && after.start == selected.start && after.text == text {
            st.last_action = Some(LastAction::Selection {
                before: selected.text,
                after,
            });
            st.no_fix = true;
        } else {
            st.invalidate_text();
        }
    }

    /// Gate the listener and hand the replacement to a thread of its own.
    ///
    /// The lock is taken by the caller and dropped here, before the thread
    /// starts: injection re-enters the listener, which needs the same lock.
    pub(super) fn start_replacement(
        self: &Arc<Self>,
        mut st: MutexGuard<'_, AppState<P>>,
        plan: Plan<P>,
        keep: Vec<Typed<P::Key>>,
        undo: Option<LastFix<P>>,
        commit: Option<Commit>,
        retry: Option<RetryContext<P>>,
    ) {
        let generation = st.generation;
        // Only the text typed *after* a finished automatic word can be
        // shortened. Manual operations and layout switches still cancel.
        st.can_edit_following_word = P::RECHECK_BUFFERED_EDITS
            && matches!(
                &commit,
                Some(Commit::Fix {
                    rule: Some(_),
                    deferred_layout: None,
                    ..
                })
            );
        st.is_replacing = true;
        st.replacement_generation = generation;
        drop(st);
        self.launch_replacement(generation, move |engine| {
            engine.replace_word(plan, keep, undo, generation, commit, retry);
        });
    }

    /// Erase what the user typed and put the replacement in its place.
    ///
    /// `keep` is the word buffer to leave behind — what is now on screen for
    /// the word still in progress, so a completion the user keeps typing over
    /// is checked as the word they can see rather than as the tail they added.
    /// `undo` carries visible keys and the original text, kept through bounded spaces.
    fn replace_word(
        self: &Arc<Self>,
        mut plan: Plan<P>,
        keep: Vec<Typed<P::Key>>,
        mut undo: Option<LastFix<P>>,
        generation: u64,
        mut commit: Option<Commit>,
        retry: Option<RetryContext<P>>,
    ) {
        // Armed for the whole replacement: whatever happens below — including a
        // panic — `is_replacing` and the injecting gate are cleared, rather than
        // leaving the listener shut for the rest of the session.
        let gate = ReplaceGuard::new(&self.state, P::injecting_flag(&self.injector));
        let automatic = matches!(&commit, Some(Commit::Fix { rule: Some(_), .. }));
        let mut trace = match &mut commit {
            Some(Commit::Fix { trace, .. }) => trace.take(),
            _ => None,
        };
        let mut report = |result| {
            if let Some(trace) = &mut trace {
                trace.delivery(result);
            }
            if automatic {
                *lock_forgiving(&self.control.last_check) = Some(result);
            }
        };

        let Some(target) = self.replacement_focus(generation) else {
            report(AutomaticCheck::Refused);
            self.abort_before_injection(generation, retry, true, gate);
            return;
        };
        let mut target_layout = match &commit {
            Some(Commit::Fix {
                deferred_layout, ..
            }) => *deferred_layout,
            Some(Commit::Undo { layout, .. }) => *layout,
            None => None,
        };
        let mut prepared = P::prepare_injection(self, &plan, generation, target_layout);
        let previous_layout = P::current_layout();
        // A layout switch in another application or the system menu need
        // not generate a physical hotkey. Do not overwrite the user's choice.
        if automatic && retry.as_ref().is_some_and(|r| r.layout != previous_layout) {
            report(AutomaticCheck::Refused);
            self.abort_before_injection(generation, retry, false, gate);
            return;
        }
        if let Some(source) = previous_layout.filter(|source| {
            automatic
                && P::VERIFIED_REPLACEMENT
                && target_layout.is_some_and(|target| target != *source)
                && !plan.preserves_buffered_layout(&self.buffered(), Some(*source), target_layout)
        }) {
            // A following word may start while the platform prepares the edit.
            // Pin the source layout and prepare an exact text edit before any switch.
            plan.verify = Some(source);
            if let Some(Commit::Fix {
                deferred_layout, ..
            }) = &mut commit
            {
                *deferred_layout = None;
            }
            if let Some(fix) = &mut undo {
                fix.retain_active_layout(source);
            }
            target_layout = None;
            prepared = P::prepare_injection(self, &plan, generation, None);
            // Pinning is another native round trip. The source observed
            // before it no longer authorizes even a text-only replacement.
            if P::current_layout() != Some(source) {
                report(AutomaticCheck::Refused);
                self.abort_before_injection(generation, retry, false, gate);
                return;
            }
        }
        if !prepared {
            report(AutomaticCheck::Refused);
            self.abort_before_injection(generation, retry, true, gate);
            return;
        }
        if plan
            .verify
            .is_some_and(|source| Some(source) != previous_layout)
        {
            report(AutomaticCheck::Refused);
            self.abort_before_injection(generation, retry, false, gate);
            return;
        }
        let layout_stayed = target_layout.is_none() || previous_layout == target_layout;
        let Some(switched) = self
            .confirm_replacement_layout(commit.as_ref(), generation)
            .ok()
            .filter(|_| {
                plan.preserves_buffered_layout(&self.buffered(), previous_layout, target_layout)
            })
        else {
            self.restore_unedited_layout(generation, previous_layout, target_layout);
            report(AutomaticCheck::Refused);
            self.abort_before_injection(generation, retry, layout_stayed, gate);
            return;
        };
        let phrase_boundary = plan.terminator.is_some_and(P::is_line_break);
        let verified_layout_undo = plan.verify.is_some()
            && matches!(
                &commit,
                Some(Commit::Undo {
                    layout: Some(_),
                    ..
                })
            );
        let undoing = matches!(commit, Some(Commit::Undo { .. }));
        let check_kept_word = automatic
            || (plan.verify.is_some()
                && matches!(&commit, Some(Commit::Undo { layout: None, .. })));
        let Some(injected) = P::inject(self, plan, generation) else {
            if !P::injection_started(&self.injector) {
                self.restore_unedited_layout(generation, previous_layout, target_layout);
                report(AutomaticCheck::Refused);
                self.abort_before_injection(generation, retry, layout_stayed, gate);
                return;
            }
            report(AutomaticCheck::Uncertain);
            let mut st = self.lock();
            if st.generation == generation {
                st.invalidate_text();
            }
            return;
        };
        // A reply describes the write in the original editor. If that
        // editor lost focus while the reply was in flight, never publish
        // undo or learning state, retry the write, or roll back its layout.
        if self
            .validate_replacement(generation, target.as_ref())
            .as_ref()
            != Some(&target)
        {
            let mut st = self.lock();
            if st.generation == generation {
                report(AutomaticCheck::Uncertain);
                st.invalidate_text();
            }
            return;
        }
        let (mut buffered, may_extend, verified, start) = match injected {
            Injection::Verified(keys, start) => {
                report(AutomaticCheck::Verified);
                (keys, layout_stayed, true, start)
            }
            #[cfg(any(test, not(target_os = "macos")))]
            Injection::Queued(keys) => {
                report(AutomaticCheck::Queued);
                (keys, false, false, None)
            }
        };
        if let Some(fix) = &mut undo {
            fix.native_position = start.and_then(|offset| {
                std::num::NonZeroU32::new(u32::try_from(offset).ok()?.checked_add(1)?)
            });
        }
        let (practice, mode) = {
            let mut st = self.lock();
            if st.generation != generation {
                return;
            }
            if &st.buffered_keys[..] != buffered.as_slice() {
                // Input arriving after the native replay snapshot moves the
                // cursor beyond our undo payload. Never restore stale text state.
                st.invalidate_text();
                return;
            }
            // The editor has confirmed delivery. Keep accounting for physical
            // typing while history and learning records are still being written.
            st.capture_after_verified_write = may_extend;
            if let Some(retry) = &retry {
                if retry.finish_completion_on_commit {
                    st.finish_completion_use(false);
                }
                if retry.clear_context_on_commit {
                    // Undo, conversion, and edits to a finished word invalidate
                    // the language evidence for the text that was replaced.
                    st.phrase.clear();
                    st.history.clear();
                }
            }
            if let Some(Commit::Fix {
                observed_language: Some(lang),
                ..
            }) = &commit
            {
                st.history.push(*lang);
            }
            (st.practice, st.mode)
        };
        let mut pending_learning = None;
        match commit {
            Some(Commit::Fix {
                from,
                to,
                kind,
                rule,
                details,
                ..
            }) => {
                if matches!(
                    kind,
                    FixKind::Layout | FixKind::LayoutSpelling | FixKind::Spelling
                ) {
                    if let (Some(focus), Some(start)) = (target, start) {
                        let before = (kind == FixKind::Spelling).then_some(from.as_str());
                        if let Some(feedback) =
                            super::Feedback::edit(start, &to, before, false, switched)
                        {
                            P::show_feedback(&focus, feedback);
                        }
                    }
                }
                if practice {
                    crate::practice::fixed(&self.control, &from, &to, kind);
                } else if kind == FixKind::Complete {
                    // Only an applied offer has a history entry to revise. A preview or
                    // a page's original-text checkpoint leaves the next choice as a new fix.
                    let previous = retry
                        .as_ref()
                        .and_then(|context| context.cycle.as_ref())
                        .filter(|cycle| !cycle.preview)
                        .and_then(|cycle| cycle.candidates.get(cycle.index));
                    self.control.record_suggestion(
                        &from,
                        to,
                        previous.map(String::as_str),
                        details,
                    );
                } else {
                    let spelling_word = if kind == FixKind::Spelling
                        && matches!(rule, Some("spelling" | "split"))
                    {
                        undo.as_ref().and_then(|fix| fix.suppress.as_deref())
                    } else {
                        None
                    };
                    self.control
                        .record_fix_with_details(&from, &to, kind, details, spelling_word);
                    if let Some(rule) = rule {
                        crate::personal::record_rule(rule, false);
                    }
                    if mode == crate::config::AppMode::Full && rule.is_some() {
                        pending_learning = Some(PendingLearning {
                            from: Some(from),
                            record_pair: rule != Some("abbreviation"),
                            to,
                            phrase_boundary,
                            manual_pair: None,
                        });
                    }
                }
            }
            Some(Commit::Undo {
                restored,
                suppress,
                rule,
                learning_pair,
                ..
            }) => {
                if let (Some(focus), Some(start), Some(text)) = (target, start, restored) {
                    if let Some(feedback) =
                        super::Feedback::edit(start, &text, None, true, switched)
                    {
                        P::show_feedback(&focus, feedback);
                    }
                }
                if !practice && mode == crate::config::AppMode::Full {
                    if let Some((from, to)) = learning_pair {
                        crate::personal::reject_confusion(&from, &to);
                    }
                }
                if practice && suppress.as_deref() == Some("akuo") {
                    let _ = self.control.practice_stage.compare_exchange(
                        1,
                        2,
                        std::sync::atomic::Ordering::Relaxed,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
                if !practice {
                    if let Some(word) = &suppress {
                        crate::complete::suppress(word);
                    }
                    self.control.record_undo(suppress);
                    if let Some(rule) = rule {
                        crate::personal::record_rule(rule, true);
                    }
                }
            }
            None => {}
        }

        let mut st = self.lock();
        // A Space can accept an offer while delivery or history recording is
        // still in progress. Revalidate before attributing that input to it.
        if st.generation == generation && st.cycle.is_some() && !st.buffered_keys.is_empty() {
            drop(st);
            let valid = self.replacement_valid(generation);
            st = self.lock();
            if !valid && st.generation == generation {
                st.invalidate_text();
            }
        }
        let replay_context = if st.generation == generation
            && !verified_layout_undo
            && st
                .buffered_keys
                .iter()
                .any(|typed| P::is_terminator(typed.key))
            && ((check_kept_word && !keep.is_empty())
                || st
                    .buffered_keys
                    .iter()
                    .any(|typed| !P::is_terminator(typed.key)))
        {
            drop(st);
            let context = (P::focus().map(Arc::new), P::current_layout());
            st = self.lock();
            Some(context)
        } else {
            None
        };
        if st.generation == generation && &st.buffered_keys[..] != buffered.as_slice() {
            if may_extend
                && st.buffered_keys.starts_with(&buffered)
                && replay_context.as_ref().is_none_or(|(focus, layout)| {
                    st.focus.as_ref() == focus.as_deref() && *layout == previous_layout
                })
            {
                // These keys arrived after native confirmation, while bookkeeping ran.
                buffered.extend_from_slice(&st.buffered_keys[buffered.len()..]);
            } else {
                st.invalidate_text();
            }
        }
        if st.generation == generation {
            // The physical keys before this write no longer describe the field.
            // Do not use them to suggest a continuation on a later shortcut.
            st.last_write = if verified && layout_stayed {
                st.text_presses.wrapping_sub(buffered.len() as u64)
            } else {
                st.text_presses
            };
            st.pending_learning = pending_learning;
            let accepted_offer = st.commit_offer(undo.as_ref(), &buffered);
            // Undo may refer to an older word; editing follows the last finished replayed word.
            let mut finished = if keep.is_empty() {
                undo.as_ref()
                    .filter(|fix| fix.terminator.is_none())
                    .map_or_else(Vec::new, |fix| fix.visible.clone())
            } else {
                keep.clone()
            };
            let whole_first_word = !finished.is_empty()
                || undo.as_ref().is_some_and(|fix| fix.terminator.is_some())
                || (undo.is_none() && !st.no_fix);
            // A completed explicit choice must not be reconsidered on acceptance.
            let check_first_word = whole_first_word && (finished.is_empty() || check_kept_word);
            finished.extend_from_slice(&buffered);
            let finished_word = last_finished_word::<P>(&finished);
            let deletion_tail = finished_word
                .filter(|&(start, word_end, end)| {
                    (whole_first_word || start > 0)
                        && word_end + 1 - start <= crate::types::MAX_WORD_KEYS
                        && end - word_end <= MAX_UNDO_SPACES
                        && !verified_layout_undo
                })
                .map(|(start, _, end)| KeySnapshot::from_slice(&finished[start..=end]));
            let finished_layout = undo.as_ref().map(|fix| fix.visible_layout);
            let tracked_spaces = undo.as_ref().map_or(0, |fix| fix.trailing_spaces.len());
            let only_spaces = tracked_spaces + buffered.len() <= MAX_UNDO_SPACES
                && buffered
                    .iter()
                    .all(|typed| P::is_terminator(typed.key) && !P::is_line_break(typed.key));
            // Undo stays possible across spaces typed while the replacement
            // lands; once the bounded suffix overflows, the correction is
            // dropped instead of erased past.
            let suffix_full = undo
                .as_ref()
                .is_some_and(|fix| fix.suffix.chars().count() + buffered.len() > MAX_UNDO_SUFFIX);
            let keep_nonempty = !keep.is_empty();
            if only_spaces && !buffered.is_empty() && !suffix_full {
                st.keys.clear();
                st.no_fix = false;
                if let Some(fix) = &mut undo {
                    fix.trailing_spaces.extend(buffered.iter().copied());
                    fix.keep.clear();
                    for _ in &buffered {
                        fix.suffix.push(' ');
                    }
                }
            } else if only_spaces && !buffered.is_empty() {
                st.keys.clear();
                st.no_fix = false;
                undo = None;
            } else if let Some(boundary) = buffered
                .iter()
                .rposition(|typed| P::is_terminator(typed.key))
            {
                st.keys
                    .replace_with(buffered[boundary + 1..].iter().copied());
                st.no_fix = false;
                st.cycle = None;
                st.pending_learning = None;
                if !accepted_offer {
                    st.phrase.clear();
                    st.history.clear();
                }
            } else {
                st.keys.replace_with(keep);
                st.keys.extend(buffered.iter().copied());
            }
            if verified_layout_undo && !buffered.is_empty() {
                // Verbatim old-layout text cannot be tracked as keys in the restored layout.
                st.keys.clear();
                st.no_fix = !buffered
                    .last()
                    .is_some_and(|typed| P::is_terminator(typed.key));
            }
            // Respect an original-text choice until its boundary, without saving an exception.
            if let Some(cycle) = &st.cycle {
                st.no_fix = !st.keys.is_empty() && cycle.index >= cycle.candidates.len();
            }
            if !only_spaces {
                if let Some(fix) = &mut undo {
                    let suffix = reading::<P>(&buffered, fix.visible_layout);
                    if buffered.iter().any(|t| P::is_line_break(t.key))
                        || fix.suffix.chars().count() + suffix.chars().count() > MAX_UNDO_SUFFIX
                    {
                        undo = None;
                    } else {
                        fix.suffix.push_str(&suffix);
                    }
                }
            }
            // Only editing this word in place can reject its spelling for this occurrence.
            st.spelling_edit = undo
                .as_ref()
                .filter(|fix| fix.is_automatic_spelling() && fix.suffix.chars().all(|ch| ch == ' '))
                .map(|fix| SpellingEdit::Corrected(fix.restore_layout, fix.restore.clone()));
            // An unacknowledged write never links two edits. Do not infer
            // the text of intervening input during an Undo transaction.
            let mut previous = None;
            if verified && target_layout.is_none() && buffered.is_empty() {
                let prior = retry.and_then(|snapshot| snapshot.last_action);
                if let Some(fix) = &mut undo {
                    fix.confirm_spelling(prior);
                } else if undoing {
                    if let (Some(LastAction::Fixed(fix)), Some(layout)) = (prior, previous_layout) {
                        previous = fix.after_verified_undo(layout);
                    }
                }
            }
            st.last_action = undo
                .or(previous)
                .map(LastAction::Fixed)
                .or_else(|| {
                    if only_spaces {
                        (|| {
                            let cycle = st.cycle.as_ref()?;
                            if cycle.index < cycle.candidates.len()
                                || cycle.trailing_spaces.is_empty()
                            {
                                return None;
                            }
                            let mut trailing_spaces: Vec<_> =
                                cycle.trailing_spaces.iter().skip(1).copied().collect();
                            trailing_spaces.extend_from_slice(&buffered);
                            Some(LastAction::Unchanged {
                                keys: KeySnapshot::from_slice(&cycle.typed),
                                terminator: cycle.trailing_spaces.first().map(|typed| typed.key),
                                trailing_spaces,
                                layout: Some(cycle.original_lang),
                            })
                        })()
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    // Expired undo must not discard explicit help for the tracked word at the caret.
                    if !st.keys.is_empty()
                        || !buffered
                            .last()
                            .is_some_and(|typed| P::is_terminator(typed.key))
                    {
                        return None;
                    }
                    LastAction::from_finished_tail(deletion_tail.as_deref()?, finished_layout)
                });
            if let Some(trace) = &mut trace {
                trace.committed(matches!(st.last_action, Some(LastAction::Fixed(_))));
            }
            st.deletion_tail = deletion_tail.or_else(|| match &st.last_action {
                Some(LastAction::Fixed(fix))
                    if finished_word.is_none()
                        && fix.terminator.is_some()
                        && !fix.visible.is_empty() =>
                {
                    let mut tail = KeySnapshot::from_slice(&fix.visible);
                    tail.extend(fix.terminator.map(|key| Typed { key, shift: false }));
                    tail.extend_from_slice(&fix.trailing_spaces);
                    Some(tail)
                }
                _ => None,
            });
            if let Some(mut preserved) = st.preserved_word_tail.take() {
                // Restore the intervening finished word preserved verbatim by
                // this correction, unless typing during the replacement
                // already finished a newer word.
                let mut seen_word = keep_nonempty;
                let finished_newer = buffered.iter().any(|typed| {
                    if P::is_terminator(typed.key) {
                        seen_word
                    } else {
                        seen_word = true;
                        false
                    }
                });
                if !finished_newer {
                    let leading = buffered
                        .iter()
                        .take_while(|typed| {
                            P::is_terminator(typed.key) && !P::is_line_break(typed.key)
                        })
                        .count();
                    preserved.extend(buffered[..leading].iter().copied());
                    if !automatic && leading == buffered.len() && !keep_nonempty {
                        st.spelling_edit = previous_layout.map(SpellingEdit::Restored);
                    }
                    st.deletion_tail = Some(preserved.into());
                }
            }
            #[cfg(target_os = "linux")]
            st.recent_presses.clear();
            if !buffered.is_empty() {
                // Further taps must use the new word and actual separators.
                st.cycle = None;
            }
            if let Some((focus, layout)) = replay_context {
                st.recheck_replayed_words(&finished, check_first_word, focus, layout);
            }
        }
        gate.finish(&mut st);
    }

    pub(crate) fn resume_after_replacement(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.is_replacing || P::input_replay_pending(&self.injector) {
            return;
        }
        let undo = std::mem::take(&mut st.pending_undo);
        let conversion = std::mem::take(&mut st.pending_conversion);
        if undo && conversion && st.generation != st.replacement_generation {
            st.suggestion_requests.clear();
            self.perform_action(st, false);
            self.ensure_word_check_worker();
        } else if undo && matches!(st.last_action, Some(LastAction::Fixed(_))) {
            st.suggestion_requests.clear();
            let retry = RetryContext::capture(&st, None);
            let Some(LastAction::Fixed(fix)) = st.last_action.take() else {
                unreachable!();
            };
            if conversion {
                self.double_tap_fixed(st, fix, retry);
            } else {
                self.undo_fix(st, fix, retry);
            }
        } else if !st.suggestion_requests.is_empty() {
            self.start_suggestion_worker(st);
        } else {
            drop(st);
            self.ensure_word_check_worker();
        }
    }

    fn restore_unedited_layout(
        &self,
        generation: u64,
        previous: Option<Language>,
        target: Option<Language>,
    ) {
        let (Some(previous), Some(target)) = (previous, target) else {
            return;
        };
        if previous == target
            || P::injection_started(&self.injector)
            || !self.control.is_enabled()
            || P::current_layout() != Some(target)
        {
            return;
        }
        // The target mapping itself can be why injection was rejected. For
        // layout-only rollback, require the initiating focus and policy.
        let focus = P::focus();
        let mode = self.focus_mode(focus.as_ref());
        let focus_known = focus.is_some() || !P::requires_focus();
        let st = self.lock();
        if st.generation == generation
            && st.focus == focus
            && focus_known
            && mode.is_some_and(|mode| mode != crate::config::AppMode::Off && mode == st.mode)
        {
            drop(st);
            let _ = P::switch_layout_to(previous);
        }
    }

    /// A refused switch did not edit text. Preserve retry context only while
    /// focus and tracked input still match; never use this after injection.
    fn abort_before_injection(
        self: &Arc<Self>,
        generation: u64,
        retry: Option<RetryContext<P>>,
        layout_stayed: bool,
        gate: ReplaceGuard<'_, AppState<P>>,
    ) {
        if self.lock().generation != generation {
            return;
        }
        let (focus, mode) = self.read_focus();
        let layout = P::current_layout();
        let mut st = self.lock();
        if st.generation != generation {
            return;
        }
        if let Some(retry) = retry.filter(|retry| {
            (if st.buffered_keys.is_empty() {
                layout.is_none() || retry.clear_context_on_commit || retry.layout == layout
            } else {
                layout_stayed && layout.is_some() && retry.layout == layout
            }) && st.focus == focus
                && (!P::requires_focus() || focus.is_some())
                && mode == Some(st.mode)
                && mode != Some(crate::config::AppMode::Off)
                && self.control.is_enabled()
        }) {
            st.keys.replace_with(retry.keys);
            st.deletion_tail = retry.deletion_tail;
            st.no_fix = retry.no_fix;
            st.last_action = retry.last_action;
            st.cycle = retry.cycle.filter(|cycle| !cycle.preview);
            st.pending_learning = retry.pending_learning;
            st.pending_undo = false;
            st.pending_conversion = false;
            st.preserved_word_tail = None;
            if let Some(layout) = layout.filter(|_| !st.buffered_keys.is_empty()) {
                st.recover_buffered_typing(focus.map(Arc::new), layout);
            }
        } else {
            st.invalidate_text();
        }
        gate.finish(&mut st);
    }
}
