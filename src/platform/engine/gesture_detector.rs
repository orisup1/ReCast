//! Bare modifier taps, double taps, and shortcut binding changes.

use super::injection::RetryContext;
use super::{AppState, Engine, LastAction, Platform};
use std::sync::{Arc, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

/// Longest a modifier press may last and still count as a *tap* rather than a hold.
/// Ctrl held down is the start of a shortcut; Ctrl let straight back up types
/// nothing and means nothing, which is what makes it usable as a gesture.
///
/// Shared rather than per-platform: this is a user-visible gesture window, and
/// three copies of it meant the gesture could come to feel different depending
/// on the OS for no reason anyone had decided on.
pub const TAP_MAX: Duration = Duration::from_millis(300);

/// Two action modifier taps inside this window request layout conversion. Wide enough not to
/// demand a drum roll, short enough that two unrelated taps a second apart are
/// not read as one gesture.
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(500);

pub(super) fn within_window(start: SystemTime, end: SystemTime, ceiling: Duration) -> bool {
    end.duration_since(start)
        .is_ok_and(|delay| delay <= ceiling)
}

pub(super) fn shortcut_matches<P: Platform>(binding: &str, key: P::Key) -> bool {
    match binding {
        "ctrl" => key == P::CTRL_LEFT || key == P::CTRL_RIGHT,
        "left_ctrl" => key == P::CTRL_LEFT,
        "right_ctrl" => key == P::CTRL_RIGHT,
        "left_shift" => key == P::SHIFT_LEFT,
        "right_shift" => key == P::SHIFT_RIGHT,
        _ => false,
    }
}

impl<P: Platform> AppState<P> {
    pub(super) fn sync_shortcuts(&mut self, config: &crate::config::Config) {
        if !self
            .shortcut_bindings
            .as_ref()
            .is_some_and(|(action, completion, undo, correction)| {
                action == &config.action_shortcut
                    && completion == &config.completion_shortcut
                    && undo == &config.undo_shortcut
                    && correction == &config.correction_shortcut
            })
        {
            if self.suggestion_worker && !self.is_replacing {
                self.generation = self.generation.wrapping_add(1);
            }
            self.suggestion_requests.clear();
            self.action_down = None;
            self.completion_down = None;
            self.last_action_tap = None;
            self.pending_undo = false;
            self.pending_conversion = false;
            self.shortcut_bindings = Some((
                config.action_shortcut.clone(),
                config.completion_shortcut.clone(),
                config.undo_shortcut.clone(),
                config.correction_shortcut.clone(),
            ));
        }
    }

    /// Undo and the completion cycle both describe the text sitting at the
    /// cursor right now. Anything that moves the text on makes both claims
    /// about something that is no longer there.
    pub(super) fn forget_gestures(&mut self) {
        self.forget_gestures_inner(false);
    }

    /// Text typed after a correction keeps that correction undoable,
    /// bounded by its tracked suffix; every other gesture is dropped.
    pub(super) fn forget_gestures_typed(&mut self) {
        self.forget_gestures_inner(true);
    }

    fn forget_gestures_inner(&mut self, keep_fix: bool) {
        if self.suggestion_worker && !self.is_replacing {
            self.generation = self.generation.wrapping_add(1);
        }
        self.suggestion_requests.clear();
        if self.cycle.as_ref().is_some_and(|cycle| cycle.preview) {
            P::hide_preview();
        }
        if !(keep_fix && matches!(self.last_action, Some(LastAction::Fixed(_)))) {
            self.last_action = None;
        }
        // A worker still needs the selected offer and its layout to validate
        // the edit. It will close the cycle when it applies the buffered text.
        if !keep_fix || !self.captures_replacement() {
            self.cycle = None;
        }
        self.last_action_tap = None;
        self.pending_undo = false;
        self.pending_conversion = false;
    }
}

impl<P: Platform> Engine<P> {
    /// A bare double tap undoes a correction or converts an unchanged word.
    /// The optional single-tap binding only undoes corrections.
    /// Both gestures require unchanged cursor and focus context.
    pub(super) fn action_tap<'a>(
        self: &'a Arc<Self>,
        mut st: MutexGuard<'a, AppState<P>>,
        key: P::Key,
        released: SystemTime,
    ) {
        let Some(down) = st.action_down.take() else {
            return;
        };
        // A held modifier is not a gesture.
        if !within_window(down, released, TAP_MAX) {
            st.last_action_tap = None;
            return;
        }
        let config = crate::config::Config::global();
        let shortcut = &config.undo_shortcut;
        let single = ((shortcut == "left_ctrl" && key == P::CTRL_LEFT)
            || (shortcut == "right_ctrl" && key == P::CTRL_RIGHT))
            && ((st.captures_replacement() && !st.selection_replacing)
                || matches!(st.last_action, Some(LastAction::Fixed(_))));
        let double = shortcut_matches::<P>(&config.action_shortcut, key);
        if !double {
            st.last_action_tap = None;
            if single {
                self.perform_action(st, true);
            }
            return;
        }
        if st
            .last_action_tap
            .take()
            .is_some_and(|prev| within_window(prev, released, DOUBLE_TAP_WINDOW))
        {
            self.perform_action(st, false);
            return;
        }
        if !st.captures_replacement()
            && st.keys.is_empty()
            && matches!(st.last_action, None | Some(LastAction::Selection { .. }))
        {
            // Selection rescue has no tracked word to pin its focus. Capture
            // the target on the first tap, before the second can edit text.
            let Some((mut next, focus)) = self.refresh_focus(st) else {
                return;
            };
            if next.focus != focus {
                next.invalidate_text();
                next.focus = focus;
            }
            st = next;
        }
        st.last_action_tap = Some(released);
        // Preview only the existing double-tap undo. Keep immediate undo,
        // selection rescue, conversion and passive suggestions independent.
        if !single && !st.is_replacing && !st.cycle.as_ref().is_some_and(|c| c.preview) {
            if let (Some(focus), Some(LastAction::Fixed(fix))) = (&st.focus, &st.last_action) {
                if let Some(feedback) = super::Feedback::before_undo(fix) {
                    P::show_feedback(focus, feedback);
                }
            }
        }
        if single {
            // A shared key must wait long enough to distinguish undo from conversion.
            let engine = Arc::clone(self);
            let bindings = st.shortcut_bindings.clone();
            if !super::launch(move || {
                thread::sleep(super::DOUBLE_TAP_WINDOW);
                let mut st = engine.lock();
                st.sync_shortcuts(&crate::config::Config::global());
                if st.last_action_tap == Some(released)
                    && st.shortcut_bindings == bindings
                    && st.held_keys.is_empty()
                {
                    st.last_action_tap = None;
                    engine.perform_action(st, true);
                }
            }) {
                st.last_action_tap = None;
            }
        }
    }

    pub(super) fn perform_action(
        self: &Arc<Self>,
        mut st: MutexGuard<'_, AppState<P>>,
        single: bool,
    ) {
        if !self.control.is_enabled() {
            return;
        }
        if st.is_replacing {
            st.pending_undo = if st.captures_replacement() {
                P::QUEUE_UNDO_DURING_REPLACEMENT
            } else {
                !single
            };
            st.pending_conversion = !single;
            return;
        }
        let Some((mut st, focus)) = self.refresh_focus(st) else {
            return;
        };
        if !single
            && st.keys.is_empty()
            && matches!(st.last_action, None | Some(LastAction::Selection { .. }))
        {
            if let Some(focus) = focus.filter(|focus| st.focus.as_ref() == Some(focus)) {
                self.rescue_selection(st, focus);
            } else {
                st.invalidate_text();
            }
            return;
        }
        if (P::requires_focus() && st.focus.is_none()) || st.focus != focus {
            st.invalidate_text();
            return;
        }
        let needs_layout = !single
            && match &st.last_action {
                Some(LastAction::Skipped(skip)) => skip.layout.is_none(),
                Some(LastAction::Unchanged { layout, .. }) => layout.is_none(),
                None => !st.keys.is_empty(),
                _ => false,
            };
        let live_layout = if needs_layout {
            let Some((next, layout)) = self.refresh_layout(st) else {
                return;
            };
            st = next;
            layout
        } else {
            None
        };
        let retry = RetryContext::capture(&st, None);
        match st.last_action.take() {
            Some(LastAction::Fixed(fix)) if !single => self.double_tap_fixed(st, fix, retry),
            Some(LastAction::Fixed(fix)) => self.undo_fix(st, fix, retry),
            Some(LastAction::Skipped(skip)) if !single => {
                if let Some(layout) = skip.layout.or(live_layout) {
                    self.manual_correct(
                        st,
                        skip.keys,
                        skip.terminator,
                        skip.trailing_spaces,
                        layout,
                        retry,
                    );
                } else {
                    st.last_action = retry.last_action;
                }
            }
            Some(action) if single => st.last_action = Some(action),
            Some(LastAction::Unchanged {
                keys,
                terminator,
                trailing_spaces,
                layout,
            }) if !single => {
                if let Some(layout) = layout.or(live_layout) {
                    self.manual_correct(
                        st,
                        keys.into_vec(),
                        terminator,
                        trailing_spaces,
                        layout,
                        retry,
                    );
                } else {
                    st.last_action = retry.last_action;
                }
            }
            None if !single && !st.keys.is_empty() => {
                if let Some(layout) = live_layout {
                    let keys = st.keys.to_vec();
                    self.manual_correct(st, keys, None, Vec::new(), layout, retry);
                }
            }
            _ => {}
        }
    }
}
