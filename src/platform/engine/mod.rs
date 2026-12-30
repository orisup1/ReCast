//! Shared listener state machine, generic over [`Platform`].
//!
//! Native adapters supply capture, focus, and injection through [`Platform`];
//! these modules own the behavior shared by Linux, macOS, and Windows:
//!
//! - [`event_handler`]: physical input, held keys, and focus validation.
//! - [`word_buffer`]: tracked text, undo state, and context invalidation.
//! - [`correction_pipeline`]: automatic correction, cycling, and replacement planning.
//! - [`suggestions`]: shared search for live shortcuts and offline previews.
//! - [`gesture_detector`]: modifier taps and shortcut binding changes.
//! - [`injection`]: guarded replacement workers, replay, and retry context.
//! - [`layout_switching`]: layout hotkeys and deferred switch confirmation.
//! - [`platform`]: the native adapter contract and selection data.
//!
//! Public re-exports keep the native adapters independent of this organization.

use crate::dictionary::Dict;
use crate::types::{lock_forgiving, AppControl};
use std::sync::{Arc, Mutex, MutexGuard};

mod correction_pipeline;
mod event_handler;
mod feedback;
mod gesture_detector;
mod injection;
mod layout_switching;
mod platform;
mod suggestions;
mod trace;
mod word_buffer;

pub use feedback::Feedback;
pub use gesture_detector::{DOUBLE_TAP_WINDOW, TAP_MAX};
pub use injection::{Injection, Plan};
pub use platform::{Platform, Preview, Selection, TimingKey, MAX_SELECTION_BYTES};
pub(crate) use suggestions::preview_completions;
pub use word_buffer::{reading, AppState, Cycle, LastAction, LastFix, LastSkip, Typed};

// Resource exhaustion must never unwind through a native input callback.
// Tests fail one launch on the calling thread without exhausting OS resources.
#[cfg(test)]
thread_local! {
    static FAIL_NEXT_LAUNCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn launch(task: impl FnOnce() + Send + 'static) -> bool {
    #[cfg(test)]
    if FAIL_NEXT_LAUNCH.replace(false) {
        return false;
    }
    std::thread::Builder::new().spawn(task).is_ok()
}

/// Everything a listener needs, in one handle: the state, the dictionaries, the
/// on/off switch and whatever injection holds.
///
/// Held in an `Arc` and cloned into each injection thread, which is what
/// replaced three different ways of passing the same five things around — a
/// `TapContext` static on macOS, captured clones on Windows, six arguments per
/// function on Linux.
pub struct Engine<P: Platform> {
    pub state: Mutex<AppState<P>>,
    pub control: Arc<AppControl>,
    pub en_dict: Dict,
    pub he_dict: Dict,
    pub injector: P::Injector,
    // Only a wakeup crosses the channel. The bounded queue and cancellation
    // state stay together under the typing lock.
    word_worker: std::sync::OnceLock<std::sync::mpsc::SyncSender<()>>,
}

impl<P: Platform> Engine<P> {
    pub fn new(
        en_dict: Dict,
        he_dict: Dict,
        control: Arc<AppControl>,
        injector: P::Injector,
    ) -> Arc<Self> {
        let engine = Arc::new(Self {
            state: Mutex::new(AppState::new()),
            control,
            en_dict,
            he_dict,
            injector,
            word_worker: std::sync::OnceLock::new(),
        });
        let listener = Arc::downgrade(&engine);
        engine.control.on_capture_change(move |change| {
            if let Some(engine) = listener.upgrade() {
                P::fade_feedback();
                let mut st = engine.lock();
                // Keep a completed edit undoable when no decision is pending.
                if matches!(change, crate::types::CaptureChange::Interrupt)
                    || st.is_replacing
                    || st.word_check_worker
                    || !st.word_checks.is_empty()
                    || st.suggestion_worker
                    || !st.suggestion_requests.is_empty()
                    || st.cycle.as_ref().is_some_and(|cycle| cycle.preview)
                {
                    st.interrupt_capture();
                } else {
                    // A direct choice is already in the document. Keep its undo,
                    // but a new tap must search with the new settings.
                    st.cycle = None;
                }
            }
        });
        engine
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn preview_ready(&self, generation: u64, choices: &Preview) -> bool {
        let mut st = self.lock();
        if st.generation != generation {
            return false;
        }
        if let Some(cycle) = st.cycle.as_mut().filter(|cycle| cycle.preview) {
            // More taps can land between dispatching and displaying a page.
            // An old callback must never acknowledge a still-invisible choice.
            if !choices.matches(cycle) {
                return false;
            }
            cycle.shown_index = Some(cycle.index);
            return true;
        }
        false
    }

    /// A presentation failure leaves the captured typing context valid.
    #[cfg(any(target_os = "macos", test))]
    pub fn cancel_preview(self: &Arc<Self>, generation: u64) {
        let mut st = self.lock();
        if st.generation == generation && st.cycle.as_ref().is_some_and(|cycle| cycle.preview) {
            P::hide_preview();
            st.cycle = None;
        } else {
            return;
        }
        drop(st);
        self.ensure_word_check_worker();
    }

    /// Last local check on the event-tap thread. The worker validates the
    /// native focus and layout before dispatch and again before writing.
    #[cfg(target_os = "macos")]
    pub fn can_defer_input(&self, generation: u64, expected: Option<&[Typed<P::Key>]>) -> bool {
        self.reserve_input(generation, expected, || Some(()))
            .is_some()
    }

    /// Finish runs under this same lock. A worker that refuses the edit
    /// must never post its release marker before the reservation exists.
    #[cfg(any(target_os = "macos", test))]
    pub fn reserve_input(
        &self,
        generation: u64,
        expected: Option<&[Typed<P::Key>]>,
        reserve: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        let st = self.lock();
        if st.generation != generation
            || !st.captures_replacement()
            || !self.control.is_enabled()
            || expected.is_some_and(|keys| keys != &*st.buffered_keys)
        {
            return None;
        }
        reserve()
    }

    #[cfg(target_os = "macos")]
    pub fn has_ready_preview(&self) -> bool {
        self.lock()
            .cycle
            .as_ref()
            .is_some_and(|cycle| cycle.preview && cycle.shown_index.is_some())
    }

    /// Defer the physical acceptance key only when a visible choice starts an edit.
    #[cfg(any(target_os = "macos", test))]
    pub fn commit_preview(self: &Arc<Self>) -> Option<u64> {
        let st = self.lock();
        if !st
            .cycle
            .as_ref()
            .is_some_and(|cycle| cycle.preview && cycle.shown_index.is_some())
        {
            return None;
        }
        self.accept_preview(st);
        let st = self.lock();
        (st.captures_replacement() && st.cycle.as_ref().is_some_and(|cycle| !cycle.preview))
            .then_some(st.generation)
    }

    fn lock(&self) -> MutexGuard<'_, AppState<P>> {
        lock_forgiving(&self.state)
    }
}

#[cfg(test)]
mod tests;
