//! Physical input capture, held-key tracking, and focus validation.

use super::gesture_detector::{shortcut_matches, within_window};
use super::word_buffer::{SpellingEdit, MAX_SUGGESTION_REQUESTS, MAX_UNDO_SPACES};
use super::{AppState, Engine, LastAction, Platform, Typed, TAP_MAX};
use crate::types::Language;
#[cfg(target_os = "linux")]
use std::collections::HashSet;
use std::sync::{Arc, MutexGuard};
use std::time::SystemTime;

type Snapshot<'a, P, T> = (MutexGuard<'a, AppState<P>>, Option<T>);

impl<P: Platform> Engine<P> {
    pub(super) fn read_focus(&self) -> (Option<P::Focus>, Option<crate::config::AppMode>) {
        self.check_focus(P::focus())
    }

    pub(super) fn check_focus(
        &self,
        focus: Option<P::Focus>,
    ) -> (Option<P::Focus>, Option<crate::config::AppMode>) {
        let mode = P::input_allowed_in(focus.as_ref())
            .then(|| self.focus_mode(focus.as_ref()))
            .flatten();
        (focus, mode)
    }

    pub(super) fn focus_mode(&self, focus: Option<&P::Focus>) -> Option<crate::config::AppMode> {
        let app = if !self.control.has_app_rules() {
            None
        } else {
            focus.and_then(P::app_id)
        };
        self.control
            .effective_app_mode(app.as_deref(), focus.is_some_and(P::is_own_focus))
    }

    /// OS queries must not prevent releases or mouse clicks from canceling work.
    /// If another event arrives meanwhile, abandon the stale event's text state.
    pub(super) fn refresh_focus<'a>(
        &'a self,
        st: MutexGuard<'a, AppState<P>>,
    ) -> Option<Snapshot<'a, P, P::Focus>> {
        let generation = st.generation;
        let revision = st.revision;
        drop(st);
        let (focus, mode) = self.read_focus();
        let mut st = self.lock();
        // A canceled query must not discard a newer cursor context.
        if st.generation != generation {
            return None;
        }
        if st.revision != revision || matches!(mode, None | Some(crate::config::AppMode::Off)) {
            st.invalidate_text();
            return None;
        }
        let mode = mode.unwrap();
        if st.mode != mode {
            st.interrupt_capture();
        }
        if st.focus != focus {
            // Foreground targets can have different layouts without a hotkey.
            crate::layout::invalidate();
            crate::personal::reset_key_timing();
            st.spelling_edit = None;
            st.phrase.clear();
            st.retype = None;
        }
        st.mode = mode;
        st.practice = self
            .control
            .practice_open
            .load(std::sync::atomic::Ordering::Relaxed)
            && focus.as_ref().is_some_and(P::is_own_focus);
        if st.practice || st.mode != crate::config::AppMode::Full {
            st.phrase.clear();
            st.retype = None;
        }
        Some((st, focus))
    }

    /// On macOS, layout queries wait for the main queue, where input callbacks
    /// also lock the engine. Revalidate the capture after querying unlocked.
    pub(super) fn refresh_layout<'a>(
        &'a self,
        st: MutexGuard<'a, AppState<P>>,
    ) -> Option<Snapshot<'a, P, Language>> {
        self.query_unlocked(st, P::current_layout)
    }

    pub(super) fn query_unlocked<'a, T>(
        &'a self,
        st: MutexGuard<'a, AppState<P>>,
        query: impl FnOnce() -> T,
    ) -> Option<(MutexGuard<'a, AppState<P>>, T)> {
        let generation = st.generation;
        let revision = st.revision;
        let replacing = st.captures_replacement();
        drop(st);
        let result = query();
        let mut st = self.lock();
        if st.generation != generation {
            return None;
        }
        if st.revision != revision || st.captures_replacement() != replacing {
            st.invalidate_text();
            return None;
        }
        Some((st, result))
    }

    /// Cancel pending work and discard text whose cursor is no longer known.
    pub fn forget_everything(&self) {
        let mut st = self.lock();
        st.invalidate_text();
        st.action_down = None;
        st.completion_down = None;
    }

    /// Keys already held when a device opens will not arrive as fresh presses.
    /// Seed physical state without inventing modifier taps or changing Caps Lock.
    #[cfg(target_os = "linux")]
    pub fn input_device_added(&self, device: usize, held: &HashSet<P::Key>) {
        let mut st = self.lock();
        st.invalidate_text();
        st.device_keys.insert(device, held.clone());
        st.held_keys.extend(held.iter().copied());
        st.action_down = None;
        st.completion_down = None;
        st.layout_hotkey = false;
        st.recent_presses.clear();
        crate::layout::invalidate();
    }

    /// Unplugged evdev devices cannot deliver releases. Cancel stale work and
    /// remove their held keys without interpreting a release as an undo tap.
    #[cfg(target_os = "linux")]
    pub fn input_device_removed(&self, device: usize, held: &HashSet<P::Key>) {
        let mut st = self.lock();
        st.invalidate_text();
        let held = st
            .device_keys
            .remove(&device)
            .unwrap_or_else(|| held.clone());
        for key in held {
            if !st.device_keys.values().any(|keys| keys.contains(&key)) {
                st.held_keys.remove(&key);
            }
        }
        st.completion_down = None;
        st.action_down = None;
        st.layout_hotkey = false;
        st.recent_presses.clear();
        crate::layout::invalidate();
    }

    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn mouse_click(&self) {
        self.lock().start_new_context();
    }

    /// A key went down.
    #[cfg(test)]
    pub fn key_press(self: &Arc<Self>, key: P::Key) {
        self.press(key, SystemTime::now(), |_| false);
    }

    /// Use native event time even when capture or replay is delayed.
    #[cfg(any(test, target_os = "macos", target_os = "windows"))]
    pub fn key_event(self: &Arc<Self>, key: P::Key, pressed: bool, timestamp: SystemTime) {
        if pressed {
            self.press(key, timestamp, |_| false);
        } else {
            self.release(key, timestamp, |_| true);
        }
    }

    /// Preserve the kernel timestamp when queued evdev events are delivered.
    #[cfg(target_os = "linux")]
    pub fn key_press_at(self: &Arc<Self>, device: usize, key: P::Key, timestamp: SystemTime) {
        self.press(key, timestamp, |st| {
            st.device_keys.entry(device).or_default().insert(key);
            st.duplicate_press(device, key, false, timestamp, P::DEDUP_WINDOW)
        });
    }

    /// Kernel repeats can be delivered together after a slow desktop reply.
    /// Their delivery spacing must not be mistaken for duplicate device reports.
    #[cfg(target_os = "linux")]
    pub fn key_repeat_at(self: &Arc<Self>, device: usize, key: P::Key, timestamp: SystemTime) {
        self.press(key, timestamp, |st| {
            st.device_keys.entry(device).or_default().insert(key);
            st.duplicate_press(device, key, true, timestamp, P::DEDUP_WINDOW)
        });
    }

    fn press(
        self: &Arc<Self>,
        key: P::Key,
        timestamp: SystemTime,
        track: impl FnOnce(&mut AppState<P>) -> bool,
    ) {
        let config = crate::config::Config::global();
        let mut st = self.lock();
        let duplicate = track(&mut st);
        st.sync_shortcuts(&config);
        if !config.personal_enabled {
            st.phrase.forget_learning();
            st.retype = None;
        }

        if duplicate {
            return;
        }
        if !P::is_modifier(key) || st.last_action_tap.is_some() {
            P::fade_feedback();
        }
        st.speculate = false;
        if !P::is_terminator(key) || P::is_line_break(key) {
            st.prepared = None;
        }
        let is_shift = key == P::SHIFT_LEFT || key == P::SHIFT_RIGHT;
        let typing_shift = is_shift
            && !st
                .held_keys
                .iter()
                .any(|&held| held != key && P::is_modifier(held));
        if !typing_shift {
            st.revision = st.revision.wrapping_add(1);
            st.press_revision = st.press_revision.wrapping_add(1);
        }
        let rules_open = self.control.word_rules_open();
        if P::is_mouse_button(key) {
            if rules_open {
                st.invalidate_text();
            } else {
                st.start_new_context();
            }
            return;
        }

        // Check for chorded shortcut BEFORE inserting the key into held_keys:
        // if a non-modifier key is pressed while a modifier (Ctrl/Alt/Super,
        // not Shift) is already held, the user is invoking a shortcut that may
        // change the text (paste, select-all, undo, etc.). The buffer no longer
        // matches what's on screen, so suppress the next correction.
        let is_modifier_key = P::is_modifier(key);
        let other_modifier_held = st.held_keys.iter().any(|&k| {
            P::is_modifier(k) && k != P::SHIFT_LEFT && k != P::SHIFT_RIGHT && k != P::CAPS_LOCK
        });
        let chorded_shortcut = !is_modifier_key && !is_shift && other_modifier_held;

        let fresh_press = st.held_keys.insert(key);
        // Noted on the way down, acted on when the modifiers come back up: that
        // is when the compositor has had the whole combination and the layout it
        // was asking for is live.
        let layout_hotkey = st.is_layout_hotkey(key);
        st.layout_hotkey |= layout_hotkey;
        if key == P::CAPS_LOCK && fresh_press {
            st.caps_lock = !st.caps_lock;
            if st.captures_replacement() {
                st.invalidate_text();
                return;
            }
        }
        // A modifier-only layout chord can split a word across two mappings.
        // Preserve normal typing rollover with two Shift keys.
        let layout_chord = layout_hotkey
            && is_modifier_key
            && key != P::CAPS_LOCK
            && (other_modifier_held
                || (!is_shift
                    && (st.held_keys.contains(&P::SHIFT_LEFT)
                        || st.held_keys.contains(&P::SHIFT_RIGHT))));
        if rules_open
            || !self.control.is_enabled()
            || (layout_chord && (st.captures_replacement() || !st.keys.is_empty()))
        {
            st.invalidate_text();
            st.action_down = None;
            st.completion_down = None;
            if !rules_open && !chorded_shortcut && P::is_terminator(key) {
                // A boundary typed while paused still ends the untracked word.
                st.no_fix = false;
            }
            return;
        }
        let is_action = shortcut_matches::<P>(&config.action_shortcut, key)
            || shortcut_matches::<P>(&config.undo_shortcut, key);
        let is_completion = shortcut_matches::<P>(&config.completion_shortcut, key);
        let is_correction = shortcut_matches::<P>(&config.correction_shortcut, key);
        let bare = fresh_press && st.held_keys.len() == 1;
        // A tap may overlap an already-held typing key; a new press still cancels it.
        let typing_rollover = fresh_press
            && st.held_keys.iter().all(|&held| {
                held == key
                    || (!P::is_modifier(held)
                        && (P::english_char_plain(held).is_some()
                            || (P::is_terminator(held) && !P::is_line_break(held))))
            });
        let suggestion_bare = bare || (typing_rollover && (is_shift || !st.captures_replacement()));
        st.completion_down =
            ((is_completion || is_correction) && suggestion_bare).then_some(timestamp);
        let action_bare = bare || (typing_rollover && !st.captures_replacement());
        st.action_down = (is_action && action_bare).then_some(timestamp);
        if st.action_down.is_none() {
            st.last_action_tap = None;
        }
        if st.suggestion_worker && !st.captures_replacement() && is_action {
            st.suggestion_requests.clear();
            st.generation = st.generation.wrapping_add(1);
        }
        if st.cycle.as_ref().is_some_and(|cycle| cycle.preview) {
            let text = P::english_char_plain(key).is_some() || P::hebrew_char(key).is_some();
            let skip = P::is_terminator(key)
                && (st.held_keys.contains(&P::SHIFT_LEFT)
                    || st.held_keys.contains(&P::SHIFT_RIGHT));
            if !skip
                && !chorded_shortcut
                && !P::is_line_break(key)
                && (text || P::is_terminator(key))
            {
                self.accept_preview(st);
                st = self.lock();
            } else if !is_correction && !is_completion && !is_shift {
                P::hide_preview();
                st.cycle = None;
            }
        }
        let preserve_spaces = P::is_terminator(key)
            && !P::is_line_break(key)
            && !chorded_shortcut
            && (st
                .last_action
                .as_mut()
                .and_then(LastAction::trailing_spaces_mut)
                .is_some_and(|spaces| spaces.len() < MAX_UNDO_SPACES)
                || (st.captures_replacement()
                    && st.buffered_keys.len() < MAX_UNDO_SPACES
                    && st
                        .buffered_keys
                        .iter()
                        .all(|typed| P::is_terminator(typed.key) && !P::is_line_break(typed.key))));
        if !is_action && !is_completion && !is_correction && !preserve_spaces {
            st.forget_gestures_typed();
        } else if preserve_spaces {
            if !st.captures_replacement() {
                if st.suggestion_worker {
                    st.generation = st.generation.wrapping_add(1);
                }
                st.cycle = None;
            }
            st.suggestion_requests.clear();
        }
        let shift = if P::english_char_plain(key).is_some_and(|c| c.is_ascii_alphabetic()) {
            st.shift_active()
        } else {
            st.held_keys.contains(&P::SHIFT_LEFT) || st.held_keys.contains(&P::SHIFT_RIGHT)
        };
        if st.captures_replacement() && st.selection_replacing && !is_action {
            st.invalidate_text();
            return;
        }

        // A bare action modifier changes no text. Keep its tap while injecting so an
        // eager undo does not cancel a half-written correction. Chords still
        // cancel below, and any later text clears the queued undo.
        if P::QUEUE_UNDO_DURING_REPLACEMENT && st.captures_replacement() && is_action && bare {
            return;
        }
        if st.captures_replacement()
            && (is_completion || is_correction)
            && suggestion_bare
            && (is_shift || P::QUEUE_UNDO_DURING_REPLACEMENT)
        {
            return;
        }

        // Command modifiers can turn injected Backspace into a destructive
        // shortcut before another physical key arrives. Preserve the safe
        // queued gestures above, but cancel all other command-modifier presses.
        if st.captures_replacement() && is_modifier_key && !is_shift {
            st.invalidate_text();
            return;
        }

        // Enter may submit or focus another field before a worker can edit it.
        if P::is_line_break(key) && st.captures_replacement() {
            st.invalidate_text();
            st.no_fix = false;
            return;
        }

        // Cancel before any OS query: the worker must see a shortcut/deletion
        // immediately, even while the compositor is slow to answer focus.
        let during_injection = !st.capture_after_verified_write
            && P::injecting_flag(&self.injector)
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
        if key == P::BACKSPACE {
            if st.can_edit_following_word
                && st.captures_replacement()
                && !during_injection
                && !st.capture_after_verified_write
                && !chorded_shortcut
                && !shift
                && st
                    .buffered_keys
                    .last()
                    .is_some_and(|typed| !P::is_terminator(typed.key))
            {
                // This key is still going to the application. Retire the
                // old press offsets and let the worker rematch the suffix.
                st.buffered_keys.pop();
                st.tracked_text.pop_back();
                st.word_checks.clear();
                return;
            }
            if during_injection || st.captures_replacement() || chorded_shortcut {
                st.invalidate_text();
                return;
            }
            // A deletion makes old press offsets ambiguous. Keep the edit
            // buffer, but discard word checks anchored before this Backspace.
            st.generation = st.generation.wrapping_add(1);
            st.word_checks.clear();
            st.tracked_text.clear();
        }
        if during_injection || chorded_shortcut || P::is_reset(key) {
            // A modifier+Space layout shortcut at an already known boundary
            // changes no captured word. Cancel old actions without suppressing
            // the first word typed under the newly selected layout.
            if chorded_shortcut
                && P::is_terminator(key)
                && !P::is_line_break(key)
                && st.keys.is_empty()
                && !st.no_fix
                && !st.captures_replacement()
                && !during_injection
            {
                st.start_new_context();
            } else {
                st.invalidate_text();
            }
            return;
        }

        let is_text = P::english_char_plain(key).is_some() || P::hebrew_char(key).is_some();
        // Unmapped keys can insert text (for example, keypad digits) or invoke
        // application commands. Their effects cannot be counted or replayed,
        // so cancel pending edits before querying focus and await a boundary.
        if !is_text && !is_modifier_key && key != P::BACKSPACE && !P::is_terminator(key) {
            st.invalidate_text();
            return;
        }
        // The worker checks focus and app policy before editing. Keep its suffix
        // accounting independent of accessibility queries on the capture path.
        // Opt-in timing records key pairs, so a protected field taking focus
        // mid-word must stop sampling before the next press or release.
        let needs_focus = !st.captures_replacement()
            && (config.personal_enabled
                || self.control.has_app_rules()
                || self
                    .control
                    .practice_open
                    .load(std::sync::atomic::Ordering::Relaxed)
                || key == P::BACKSPACE
                || preserve_spaces
                || (st.pending_learning.is_some() && !is_modifier_key)
                || (P::is_terminator(key)
                    && (!st.keys.is_empty()
                        || matches!(st.spelling_edit, Some(SpellingEdit::Restored(_)))))
                || (is_text && st.keys.is_empty()));
        let focus = if needs_focus {
            let Some((next, focus)) = self.refresh_focus(st) else {
                return;
            };
            st = next;
            focus
        } else {
            None
        };

        if key == P::BACKSPACE {
            st.finish_completion_use(false);
            st.phrase.clear();
            st.pending_learning = None;
        } else if !st.captures_replacement() && (is_text || P::is_terminator(key)) {
            // Pending learning requires a fresh, allowed focus above. A
            // second OS permission query here would hold the typing lock.
            if let Some(pending) = st.pending_learning.take() {
                if let Some(from) = &pending.from {
                    if !st.practice
                        && st.mode == crate::config::AppMode::Full
                        && self.control.is_enabled()
                        && st.focus == focus
                    {
                        if pending.record_pair {
                            crate::personal::record_confusion(from, &pending.to);
                        }
                        crate::personal::record_word(&pending.to);
                        if pending.phrase_boundary {
                            st.phrase.clear();
                        } else if pending.record_pair {
                            // A spacing repair commits up to four words at once.
                            // Only the in-memory context sees the individual words.
                            for word in pending.to.split(' ') {
                                st.retain_phrase_word(word);
                            }
                        } else {
                            // Never break an arbitrary abbreviation into training words.
                            st.retain_phrase_word(&pending.to);
                        }
                    }
                } else if st.keys.is_empty() {
                    // A suggestion made after Space was already a finished word.
                    // Advancing to the next word accepts it without another Space.
                    if self.control.is_enabled() && st.focus == focus {
                        st.accept_offer(&pending.to, pending.manual_pair.as_ref());
                    } else {
                        st.finish_completion_use(false);
                    }
                } else if P::is_terminator(key) {
                    st.pending_learning = Some(pending);
                } else {
                    st.finish_completion_use(false);
                }
                // Continuing a completion is not acceptance of the offered word.
            }
        }

        let preparation_gap = if fresh_press
            && self.tracks_key_timing(&st, &config)
            && (!P::requires_focus() || focus.is_some())
        {
            crate::personal::record_key_press(key.into(), timestamp)
        } else {
            crate::personal::MIN_PREPARATION_GAP
        };

        if key == P::BACKSPACE {
            if st.focus != focus {
                st.invalidate_text();
            } else if !st.keys.is_empty() {
                if st.can_remember_retype(&config) {
                    let Some((next, layout)) = self.refresh_layout(st) else {
                        return;
                    };
                    st = next;
                    st.remember_retype(layout);
                }
                st.keys.pop();
                if let Some(retype) = &mut st.retype {
                    retype.backspaced = true;
                }
                if st.keys.is_empty() && !st.no_fix {
                    st.deletion_tail.get_or_insert_default();
                }
                st.pop_fix_suffix();
            } else if let Some(mut tail) = st.deletion_tail.take() {
                if tail.is_empty() {
                    st.retype = None;
                }
                tail.pop();
                // Re-enter the known word only after its separators are gone.
                // Until then the current word is still empty.
                if tail
                    .last()
                    .is_some_and(|typed| !P::is_terminator(typed.key))
                {
                    // The reopened word may already have contributed to the
                    // language run. Its next Space must not count it twice.
                    st.history.clear();
                    let start = tail
                        .iter()
                        .rposition(|typed| P::is_terminator(typed.key))
                        .map_or(0, |index| index + 1);
                    st.keys.replace_with(tail.drain(start..));
                    st.expects_identifier = std::mem::take(&mut st.last_identifier);
                    // Removing the separator can be the entire deletion when
                    // the repair consists of adding missing final letters.
                    if let Some(retype) = &mut st.retype {
                        retype.backspaced = true;
                    }
                    st.deletion_tail = None;
                } else {
                    st.deletion_tail = Some(tail);
                }
                st.pop_fix_suffix();
                st.no_fix = false;
            } else {
                // A cursor move, shortcut, or unknown prefix still requires a boundary.
                st.invalidate_text();
            }
        } else if P::is_terminator(key) {
            if !P::is_line_break(key) {
                st.track_text_press(Typed { key, shift });
            }
            self.word_finished(st, key, shift, focus, &config);
        } else if is_text {
            let new_focus = st.focus.is_some() && focus.is_some() && st.focus != focus;
            if (st.keys.is_empty() || new_focus) && !st.captures_replacement() {
                st.spelling_edit = None;
                if st
                    .deletion_tail
                    .as_ref()
                    .is_some_and(|tail| !tail.is_empty())
                {
                    st.retype = None;
                }
                if st.focus != focus {
                    st.deletion_tail = None;
                }
                // A new target starts a new capture. Keep this separate from
                // action focus checks: undo must still reject the old target.
                if new_focus {
                    st.start_new_context();
                }
                st.focus = focus;
                let generation = st.generation;
                let revision = st.revision;
                let suppressed = st.no_fix;
                let practice = st.practice;
                drop(st);
                // With exclusions, resume at a word boundary without asking
                // a newly focused (possibly excluded) field for its value.
                let empty = suppressed
                    && (!self.control.has_app_rules() || practice)
                    && P::input_empty(&self.injector);
                st = self.lock();
                if st.generation != generation {
                    return;
                }
                if st.revision != revision {
                    st.invalidate_text();
                    return;
                }
                if empty {
                    st.no_fix = false;
                }
            }
            let suffix_layout = if !st.captures_replacement()
                && matches!(st.last_action, Some(LastAction::Fixed(_)))
            {
                let Some((next, layout)) = self.refresh_layout(st) else {
                    return;
                };
                st = next;
                layout
            } else {
                None
            };
            let typed = Typed { key, shift };
            st.push_key(typed);
            st.track_text_press(typed);
            if !st.captures_replacement() {
                st.push_fix_suffix_key(typed, suffix_layout);
            }
            if st.captures_replacement() && st.buffered_keys.is_empty() {
                // An overflowing replay buffer cannot describe the visible suffix.
                st.invalidate_text();
                return;
            }
            if !st.captures_replacement() && st.keys.is_empty() {
                // The word buffer gave up on an overlong token.
                st.spelling_edit = None;
                st.deletion_tail = None;
                st.retype = None;
                st.no_fix = true;
            }
            // Only wake an already-running worker. Never start a thread,
            // allocate a candidate list or read a layout on a letter press.
            // Input arriving in a batch can outrun a complete scan. In
            // that case avoid scheduler contention and do one check at Space.
            let gap = st
                .last_letter
                .replace(timestamp)
                .and_then(|previous| timestamp.duration_since(previous).ok());
            if gap.is_some_and(|d| d >= preparation_gap)
                && self.word_worker.get().is_some()
                && !st.is_replacing
                && !st.no_fix
                && !st.expects_identifier
                && st.mode == crate::config::AppMode::Full
                && !st.practice
                && config.automatic_spelling_enabled()
                && (config.spell_min_len.max(7)..=24).contains(&st.keys.len())
                && P::english_char_plain(key).is_some_and(|ch| ch.is_ascii_alphabetic())
            {
                st.speculate = true;
                self.wake_word_check_worker(st);
            }
        }
    }

    /// A key came back up.
    ///
    /// Track held keys and configured modifier taps. Only a short, bare
    /// press/release pair counts; chords and holds retain their normal meaning.
    #[cfg(test)]
    pub fn key_release(self: &Arc<Self>, key: P::Key) {
        self.release(key, SystemTime::now(), |_| true);
    }

    /// A physical key stays down until every device holding it releases it.
    #[cfg(target_os = "linux")]
    pub fn key_release_at(self: &Arc<Self>, device: usize, key: P::Key, timestamp: SystemTime) {
        self.release(key, timestamp, |st| {
            if let Some(keys) = st.device_keys.get_mut(&device) {
                keys.remove(&key);
            }
            !st.device_keys.values().any(|keys| keys.contains(&key))
        });
    }

    fn release(
        self: &Arc<Self>,
        key: P::Key,
        timestamp: SystemTime,
        track: impl FnOnce(&mut AppState<P>) -> bool,
    ) {
        let config = crate::config::Config::global();
        let mut st = self.lock();
        // A release without a recorded hold cannot complete an armed tap.
        if !track(&mut st) || !st.held_keys.remove(&key) {
            return;
        }
        st.sync_shortcuts(&config);
        // Ordinary releases change no text; do not cancel an in-flight focus check.
        let is_shift = key == P::SHIFT_LEFT || key == P::SHIFT_RIGHT;
        if P::is_modifier(key) && (!is_shift || st.layout_hotkey) {
            st.revision = st.revision.wrapping_add(1);
        }
        // A layout hotkey has been let go of. Drop the cached layout rather than
        // let the next word be anchored on what was true before it — the 300 ms
        // TTL is otherwise long enough to decide a word or two against the wrong
        // layout and inject the result under the right one.
        if st.layout_hotkey && P::is_modifier(key) {
            st.layout_hotkey = false;
            st.retype = None;
            crate::layout::invalidate();
        }
        if self.control.word_rules_open() {
            st.invalidate_text();
            st.action_down = None;
            st.completion_down = None;
            return;
        }
        if !self.control.is_enabled() {
            st.action_down = None;
            st.completion_down = None;
            st.last_action_tap = None;
            return;
        }

        // Ordinary releases have no text action. Tracking the held key above
        // is enough unless personalization needs its timing; an accessibility
        // round trip here only delays the next key and any queued undo tap.
        let is_action = shortcut_matches::<P>(&config.action_shortcut, key)
            || shortcut_matches::<P>(&config.undo_shortcut, key);
        let is_completion = shortcut_matches::<P>(&config.completion_shortcut, key);
        let is_correction = shortcut_matches::<P>(&config.correction_shortcut, key);
        let short_tap = |down| within_window(down, timestamp, TAP_MAX);
        if is_shift
            && ((is_action && st.action_down.is_some_and(short_tap))
                || ((is_completion || is_correction) && st.completion_down.is_some_and(short_tap)))
        {
            // A deliberate Shift tap takes priority over pending automatic work.
            st.revision = st.revision.wrapping_add(1);
            st.press_revision = st.press_revision.wrapping_add(1);
        }
        if !is_action && !is_completion && !is_correction && !config.personal_enabled {
            return;
        }

        if self.tracks_key_timing(&st, &config)
            || self.control.has_app_rules()
            || self
                .control
                .practice_open
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            let Some((next, focus)) = self.refresh_focus(st) else {
                return;
            };
            st = next;
            if self.tracks_key_timing(&st, &config) && (!P::requires_focus() || focus.is_some()) {
                crate::personal::record_key_release(key.into(), timestamp);
            }
        }

        if is_action {
            self.action_tap(st, key, timestamp);
            return;
        }
        if !(is_completion || is_correction) || !st.completion_down.take().is_some_and(short_tap) {
            return;
        }
        if !self.control.is_enabled() {
            return;
        }
        if st.captures_replacement()
            && (st.selection_replacing
                || !(key == P::SHIFT_LEFT
                    || key == P::SHIFT_RIGHT
                    || P::QUEUE_UNDO_DURING_REPLACEMENT))
        {
            return;
        }
        self.queue_suggestion(st, is_correction);
    }

    fn tracks_key_timing(&self, st: &AppState<P>, config: &crate::config::Config) -> bool {
        config.personal_enabled
            && !st.practice
            && st.mode == crate::config::AppMode::Full
            && !st.captures_replacement()
            && self.control.is_enabled()
    }

    pub(super) fn queue_suggestion(
        self: &Arc<Self>,
        mut st: MutexGuard<'_, AppState<P>>,
        correction: bool,
    ) {
        if st.suggestion_requests.len() < MAX_SUGGESTION_REQUESTS {
            st.suggestion_requests.push_back(correction);
        }
        self.start_suggestion_worker(st);
    }

    pub(super) fn start_suggestion_worker(self: &Arc<Self>, mut st: MutexGuard<'_, AppState<P>>) {
        if st.suggestion_requests.is_empty()
            || st.suggestion_worker
            || st.is_replacing
            || P::input_replay_pending(&self.injector)
        {
            return;
        }
        st.suggestion_worker = true;
        drop(st);
        let engine = Arc::clone(self);
        if !super::launch(move || loop {
            let mut st = engine.lock();
            if st.is_replacing || P::input_replay_pending(&engine.injector) {
                st.suggestion_worker = false;
                return;
            }
            let Some(correction) = st.suggestion_requests.pop_front() else {
                st.suggestion_worker = false;
                drop(st);
                engine.ensure_word_check_worker();
                return;
            };
            engine.request_suggestion(st, correction);
        }) {
            let mut st = self.lock();
            st.suggestion_worker = false;
            st.suggestion_requests.clear();
            self.wake_word_check_worker(st);
        }
    }
}
