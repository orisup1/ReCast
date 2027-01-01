use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::config::Config;

/// Supported layout languages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Language {
    English,
    Hebrew,
}

impl Language {
    /// Opposite layout.
    pub fn other(self) -> Self {
        match self {
            Language::English => Language::Hebrew,
            Language::Hebrew => Language::English,
        }
    }
}

/// Runtime configuration. Menu edits replace values under a short-held lock;
/// callers take snapshots so dictionary searches never hold up a settings edit.
static GLOBAL_CONFIG: OnceLock<Mutex<Arc<Config>>> = OnceLock::new();

impl Config {
    fn store() -> &'static Mutex<Arc<Self>> {
        GLOBAL_CONFIG.get_or_init(|| Mutex::new(Arc::default()))
    }

    pub fn global() -> Arc<Self> {
        Arc::clone(&lock_forgiving(Self::store()))
    }

    pub fn update_live(update: impl FnOnce(&mut Config)) {
        update(Arc::make_mut(&mut *lock_forgiving(Self::store())));
    }
}

/// Take a lock, accepting one poisoned by a panic elsewhere.
///
/// Poisoning is a warning that some other thread died partway through a write,
/// and for most programs `unwrap` is the right response: fail loudly rather
/// than read half-updated data. This one is a keyboard listener, and the
/// calculation is different in both directions.
///
/// The state behind these locks is a few keystrokes of a word in progress.
/// Nothing about it is worth a crash, and the recovery — a wrong correction on
/// the word being typed, at worst — is one the undo gesture already exists for.
/// Against that: every keystroke handler, on every device thread, takes this
/// lock. `unwrap` there means one panic anywhere does not stop one thread, it
/// stops every thread that touches the keyboard afterwards, one keystroke at a
/// time, while the process stays up and looks healthy. That is the failure this
/// avoids — see [`ReplaceGuard`], which handles the other half of it.
pub fn lock_forgiving<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The part of a platform's listener state that a replacement has to put back.
///
/// Each platform owns its own `AppState` (the key types differ: `evdev::KeyCode`,
/// `rdev::Key`), so this is the sliver they have in common — enough for
/// [`ReplaceGuard`] to be written once instead of three times.
pub trait Replaceable {
    /// The gate that makes the listener ignore keystrokes while a correction is
    /// being injected, so it does not read its own output as user input.
    fn set_replacing(&mut self, replacing: bool);
    /// Keys the user managed to type during the replacement. Dropped rather
    /// than replayed when a replacement fails: they belong after text that was
    /// never typed.
    fn clear_buffered(&mut self);
}

/// Clears the replacement gates however the replacement ends — including by
/// panic.
///
/// Injection runs on its own thread and sets two flags before it starts:
/// `is_replacing` in the listener state and, on macOS and Windows, an
/// `injecting` atomic. Both used to be cleared only by the last lines of
/// `replace_word`, which is fine right up until something in between panics.
/// Then they stay set: `is_replacing` makes every future correction return
/// early, and `injecting` makes the listener discard every key the user types.
/// The daemon keeps running, the tray still says "Enabled", and the keyboard
/// quietly stops working.
///
/// A guard makes the clearing structural rather than something the happy path
/// remembers to do. The normal path still writes back the corrected buffer
/// itself — only the gates are the guard's business, because they are the two
/// pieces of state whose failure mode is silence.
pub struct ReplaceGuard<'a, S: Replaceable> {
    state: &'a Mutex<S>,
    injecting: Option<&'a AtomicBool>,
    armed: bool,
}

impl<'a, S: Replaceable> ReplaceGuard<'a, S> {
    /// Arm the guard for a replacement that is about to start. `injecting` is
    /// `None` on Linux, which gates on `is_replacing` alone.
    pub fn new(state: &'a Mutex<S>, injecting: Option<&'a AtomicBool>) -> Self {
        Self {
            state,
            injecting,
            armed: true,
        }
    }

    /// Reopen capture under the same lock that commits the final text state.
    /// Consuming the guard prevents its destructor from clearing a later rewrite.
    pub fn finish(mut self, state: &mut S) {
        self.armed = false;
        self.clear(state);
    }

    fn clear(&self, state: &mut S) {
        if let Some(flag) = self.injecting {
            flag.store(false, Ordering::Relaxed);
        }
        state.set_replacing(false);
        state.clear_buffered();
    }
}

impl<S: Replaceable> Drop for ReplaceGuard<'_, S> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // `lock_forgiving`, not `lock().unwrap()`: unwinding through a second
        // panic would abort the process, and this runs precisely when the first
        // one may already have poisoned this lock.
        {
            let mut st = lock_forgiving(self.state);
            self.clear(&mut st);
        }
    }
}

/// Privacy-safe description of an inference that stayed unchanged.
///
/// Carries only a stable bucket tag and the margin to the joint threshold; it
/// never carries a typed word. Counts are kept only when `rule_stats = true`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Abstain {
    pub(crate) tag: &'static str,
    /// How close the rejected winner came to the shared threshold, if it was
    /// competitive enough to score against it.
    pub(crate) lead: Option<f32>,
}

/// Longest run of keys that can still be treated as one word.
///
/// Most speculative searches stop much earlier — spelling and edited-prefix
/// completion stop at 20 characters, while exact completion can use this full
/// tracked range. Past this point the buffer is being filled
/// with something that is provably never going to be corrected: a base64 blob,
/// a URL, a path, a key held down. Held at 64 rather than 20 because the buffer
/// also has to hold the punctuation a word ends with and, once the split
/// fallback is on, two words run together.
pub const MAX_WORD_KEYS: usize = 64;

/// Invisible separators and direction overrides can disguise a token or
/// reorder neighboring text in a native overlay. Hebrew vowel marks are visible.
pub(crate) fn hidden_control(c: char) -> bool {
    c.is_control()
        || matches!(c,
        '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' |
        '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// The keys of the word being typed, with a hard ceiling.
///
/// This used to be a bare `Vec` that only ever shrank when the user finished a
/// word, pressed a cursor key or clicked — so a long unbroken token grew it
/// without limit and then paid to fold the whole thing into two strings that
/// no dictionary was ever going to match.
///
/// The ceiling cannot simply drop the excess keys: the buffer has to keep
/// agreeing character-for-character with what is on screen, because that is
/// what the erase count is computed from, and a buffer holding the first 64
/// characters of a 200-character token would erase 64 of the wrong ones. Nor
/// can it keep the *last* 64, which stays consistent but lets a fragment of a
/// long token be "corrected" as if it were a word.
///
/// So an over-long run gives up on the word entirely: the buffer empties and
/// stays empty until something ends the word. Every existing reset already
/// calls [`clear`](Self::clear), and an emptied buffer already means "nothing
/// to check" at a terminator, so the give-up state needs no handling anywhere
/// else — it reads as a word that was never typed, which is exactly what a
/// 200-character token is.
pub struct WordBuffer<T> {
    keys: Vec<T>,
    /// Set when the run got too long. Cleared by [`clear`](Self::clear), i.e.
    /// at the next word boundary.
    given_up: bool,
}

impl<T> WordBuffer<T> {
    pub fn new() -> Self {
        Self {
            keys: Vec::new(),
            given_up: false,
        }
    }

    /// Add a key to the word, unless the word has already grown past being one.
    pub fn push(&mut self, key: T) {
        if self.given_up {
            return;
        }
        if self.keys.len() >= MAX_WORD_KEYS {
            self.give_up();
            return;
        }
        self.keys.push(key);
    }

    /// Backspace. A word already given up on has nothing to take back.
    pub fn pop(&mut self) {
        self.keys.pop();
    }

    /// End the word: drop the keys and start listening again.
    ///
    /// Reuse the bounded allocation across words. An overlong token
    /// still releases it in `give_up`.
    pub fn clear(&mut self) {
        self.keys.clear();
        self.given_up = false;
    }

    /// Give up on the current word without ending it — the keys still being
    /// typed belong to a token that is not a word, and must not be checked as
    /// the tail of one.
    fn give_up(&mut self) {
        self.keys.clear();
        self.keys.shrink_to_fit();
        self.given_up = true;
    }

    /// Start the word again from `keys` — what is on screen after a correction
    /// has landed. Never more than the ceiling.
    pub fn replace_with(&mut self, keys: impl IntoIterator<Item = T>) {
        self.keys.clear();
        self.given_up = false;
        self.extend(keys);
    }

    /// Append, respecting the ceiling — the keys typed while a correction was
    /// being injected, replayed after it.
    pub fn extend(&mut self, keys: impl IntoIterator<Item = T>) {
        for key in keys {
            self.push(key);
        }
    }
}

impl<T> Default for WordBuffer<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// So `&buffer` still reads as `&[T]` everywhere it is passed to the pipelines.
impl<T> std::ops::Deref for WordBuffer<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.keys
    }
}

/// Which pipeline produced a correction — the one thing a user reading the
/// history needs that the two words alone don't tell them, since "this was a
/// layout switch" and "this was a guess about my spelling" are answered very
/// differently.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FixKind {
    /// The word was retyped in the other keyboard layout.
    Layout,
    /// The speller rewrote it in the current language.
    Spelling,
    /// A configured shortcut expanded automatically.
    Abbreviation,
    /// The layout changed and the alternate reading was spell-corrected.
    LayoutSpelling,
    /// The completion key finished a partial word.
    Complete,
}

impl FixKind {
    /// One-word tag for the history line.
    pub fn tag(self) -> &'static str {
        match self {
            FixKind::Layout => "layout",
            FixKind::Spelling => "spell",
            FixKind::Abbreviation => "abbrev",
            FixKind::LayoutSpelling => "layout+spell",
            FixKind::Complete => "complete",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Layout => "Keyboard layout",
            Self::Spelling => "Spelling",
            Self::Abbreviation => "Abbreviation",
            Self::LayoutSpelling => "Layout and spelling",
            Self::Complete => "Suggestion",
        }
    }

    fn uses_spelling(self) -> bool {
        matches!(self, Self::Spelling | Self::LayoutSpelling)
    }
}

/// One correction as it happened, for the recent-corrections history.
#[derive(Clone, Debug)]
pub struct Correction {
    /// What was on screen before.
    pub from: String,
    spelling_word: Option<String>,
    // Captured when the undo lands. Re-parsing displayed text would lose
    // the layout and punctuation rules used for the actual exception.
    session_word: Option<String>,
    /// What replaced it.
    pub to: String,
    pub kind: FixKind,
    /// Decision evidence retained only with the bounded in-memory history.
    pub details: String,
    /// Wall-clock time, for the log line. Read by the TUI, which macOS does
    /// not build (the event tap owns the main run loop there).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub at: jiff::ZonedDateTime,
    /// Set when the undo gesture took this one back.
    pub undone: bool,
}

impl Correction {
    pub fn paused_word(&self) -> Option<&str> {
        self.session_word
            .as_deref()
            .filter(|word| crate::complete::suppressed(word))
    }

    pub fn resume_word(&self) -> String {
        let Some(word) = self.paused_word() else {
            return "This word is already active for this session.".into();
        };
        crate::complete::resume_word(word);
        let note = if crate::complete::ignored(word) || crate::complete::learned(word) {
            "A saved exception still applies. Review Word rules in Settings."
        } else {
            "Normal rules will apply next time you type it."
        };
        format!("Removed the session exception for \u{2068}{word}\u{2069}. {note}")
    }

    /// Existing rules may use the displayed token, including its punctuation.
    pub fn ignore_status(&self) -> Option<(&str, bool)> {
        if crate::complete::ignored(&self.from) {
            return Some((&self.from, true));
        }
        let word = self.spelling_word.as_deref()?;
        Some((word, crate::complete::ignored(word)))
    }

    pub fn inspection(&self) -> String {
        format!(
            "Changed \u{2068}{:?}\u{2069} to \u{2068}{:?}\u{2069}  ·  {}  ·  {}\n\n{}",
            self.from,
            self.to,
            self.kind.label(),
            if self.undone { "Undone" } else { "Applied" },
            self.details
        )
    }
}

/// How many corrections are kept. Long enough to answer "what did it just
/// change?" after a few more words, short enough to stay a glance rather than a
/// log to read.
const HISTORY_LEN: usize = 20;
const LIVE_LOG_LEN: usize = 500;

/// Explicitly started, memory-only log for the live viewer.
pub struct LiveLog {
    active: AtomicBool,
    lines: Mutex<VecDeque<String>>,
    last_issue: Mutex<Option<&'static str>>,
}

impl LiveLog {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            lines: Mutex::new(VecDeque::new()),
            last_issue: Mutex::new(None),
        }
    }

    pub fn start(&self) {
        *lock_forgiving(&self.last_issue) = None;
        lock_forgiving(&self.lines).clear();
        self.active.store(true, Ordering::Release);
    }

    pub fn stop(&self) {
        let _lines = lock_forgiving(&self.lines);
        self.active.store(false, Ordering::Release);
    }

    pub fn close(&self) {
        self.stop();
        lock_forgiving(&self.lines).clear();
        *lock_forgiving(&self.last_issue) = None;
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn push(&self, message: String) {
        if !self.active() {
            return;
        }
        let mut lines = lock_forgiving(&self.lines);
        if !self.active() {
            return;
        }
        if lines.len() == LIVE_LOG_LEN {
            lines.pop_front();
        }
        lines.push_back(format!(
            "[{}] {message}",
            jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S")
        ));
    }

    pub fn correction(&self, from: &str, to: &str, kind: FixKind) {
        if self.active() {
            self.push(format!("{}: {from:?} -> {to:?}", kind.tag()));
        }
    }

    pub fn undo(&self, from: &str, to: &str) {
        if self.active() {
            self.push(format!("undo: {to:?} -> {from:?}"));
        }
    }

    /// Record actionable health changes once, without logging normal focus changes.
    pub fn observe_health(&self, health: &str) {
        if !self.active() {
            return;
        }
        let issue = [
            "Accessibility permission unavailable",
            "Keyboard listener unavailable",
            "Keyboard layout unavailable",
            "Keyboard mapping unavailable or unsupported",
            "Unsupported keyboard mapping",
            "Cannot identify this application",
        ]
        .into_iter()
        .find(|prefix| health.starts_with(prefix));
        let mut last = lock_forgiving(&self.last_issue);
        if issue == *last {
            return;
        }
        if let Some(issue) = issue {
            self.push(format!("Issue: {health}"));
            *last = Some(issue);
        } else if (health.starts_with("Active") || health.starts_with("Enabled"))
            && last.take().is_some()
        {
            self.push("Issue cleared".into());
        }
    }

    pub fn text(&self) -> String {
        lock_forgiving(&self.lines)
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Capture the action when drawing the control. A queued Resume click can
/// arrive after the timer expires and must never start another pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseAction {
    Pause,
    Resume { minutes: u64 },
}

impl PauseAction {
    const MINUTES: u64 = 30;

    fn from_remaining(left: Option<Duration>) -> Self {
        match left {
            Some(left) => Self::Resume {
                minutes: remaining_seconds(left).div_ceil(60),
            },
            None => Self::Pause,
        }
    }

    pub fn resumes(self) -> bool {
        matches!(self, Self::Resume { .. })
    }

    pub fn label(self) -> String {
        match self {
            Self::Pause => format!("Pause for {} minutes", Self::MINUTES),
            Self::Resume { minutes } => format!("Resume (paused, {minutes} min left)"),
        }
    }

    pub fn apply(self, control: &AppControl) {
        match self {
            Self::Pause if control.is_enabled() => {
                control.pause_for(Duration::from_secs(Self::MINUTES * 60))
            }
            Self::Pause => (),
            Self::Resume { .. } => control.resume(),
        }
    }
}

pub fn remaining_seconds(left: Duration) -> u64 {
    left.as_secs()
        .saturating_add(u64::from(left.subsec_nanos() != 0))
}

pub(crate) enum CaptureChange {
    /// The current text and pending learning can no longer be trusted.
    Interrupt,
    /// Only decisions made under earlier correction settings are stale.
    CorrectionSettings,
}

/// Diagnostic categories only. The status endpoint must never receive the
/// planner's detailed explanation, which can contain the captured word.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AutomaticCheck {
    Kept,
    Ambiguous,
    FocusChanged,
    Unsupported,
    Refused,
    Uncertain,
    Verified,
    #[cfg(any(test, not(target_os = "macos")))]
    Queued,
}

/// Shared runtime state between the keyboard listener and the optional GUI.
pub struct AppControl {
    pub excluded_apps: Mutex<Vec<String>>,
    pub layout_only_apps: Mutex<Vec<String>>,
    pub manual_only_apps: Mutex<Vec<String>>,
    pub listener_ready: AtomicBool,
    pub practice_open: AtomicBool,
    word_rules_open: AtomicBool,
    draft_editing: AtomicBool,
    on_capture_change: OnceLock<Box<dyn Fn(CaptureChange) + Send + Sync>>,
    pub practice_stage: std::sync::atomic::AtomicU8,
    enabled: AtomicBool,
    fixed_count: AtomicU64,
    undo_count: AtomicU64,
    /// Session totals for spelling advice, independent of the bounded history.
    spelling_count: AtomicU64,
    spelling_undo_count: AtomicU64,
    /// Set while correction is paused for a stretch (the tray's "Pause for 30
    /// minutes"), cleared by any explicit enable/disable. A pause is not the
    /// same as being switched off: it expires by itself and it does not change
    /// what the user gets back when it does.
    paused_until: Mutex<Option<Instant>>,
    paused_app: Mutex<Option<String>>,
    history: Mutex<VecDeque<Correction>>,
    pub live_log: LiveLog,
    pub(crate) last_check: Mutex<Option<AutomaticCheck>>,
}

impl AppControl {
    /// Create a new control and register the provided config globally.
    pub fn new_with_config(cfg: Config) -> Self {
        let excluded_apps = Mutex::new(cfg.excluded_apps.clone());
        let layout_only_apps = Mutex::new(cfg.layout_only_apps.clone());
        let manual_only_apps = Mutex::new(cfg.manual_only_apps.clone());
        let _ = GLOBAL_CONFIG.set(Mutex::new(Arc::new(cfg)));
        Self {
            excluded_apps,
            layout_only_apps,
            manual_only_apps,
            listener_ready: AtomicBool::new(false),
            practice_open: AtomicBool::new(false),
            word_rules_open: AtomicBool::new(false),
            draft_editing: AtomicBool::new(false),
            on_capture_change: OnceLock::new(),
            practice_stage: std::sync::atomic::AtomicU8::new(0),
            enabled: AtomicBool::new(true),
            fixed_count: AtomicU64::new(0),
            undo_count: AtomicU64::new(0),
            spelling_count: AtomicU64::new(0),
            spelling_undo_count: AtomicU64::new(0),
            paused_until: Mutex::new(None),
            paused_app: Mutex::new(None),
            history: Mutex::new(VecDeque::with_capacity(HISTORY_LEN)),
            live_log: LiveLog::new(),
            last_check: Mutex::new(None),
        }
    }

    /// A control wired to the shipped defaults, for tests that need one
    /// without caring how it is configured.
    ///
    /// `GLOBAL_CONFIG` is a `OnceLock` shared by every test in the binary, so
    /// the first caller wins and the rest are no-ops — which is why this uses
    /// the defaults rather than anything a single test would want to vary.
    #[cfg(test)]
    pub fn new_for_test() -> Self {
        Self::new_with_config(Config::default())
    }

    /// As [`new_with_config`](Self::new_with_config), but starting from the
    /// enabled state the user left behind last time (see `crate::prefs`).
    pub fn new_with_config_and_state(cfg: Config, enabled: bool) -> Self {
        let control = Self::new_with_config(cfg);
        control.enabled.store(enabled, Ordering::Relaxed);
        control
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && self.pause_remaining().is_none()
    }

    /// The listener must drop queued edits even if correction resumes before
    /// the next key or the next worker check.
    pub(crate) fn on_capture_change(&self, cancel: impl Fn(CaptureChange) + Send + Sync + 'static) {
        self.on_capture_change.get_or_init(|| Box::new(cancel));
    }

    pub(crate) fn cancel_capture(&self, change: CaptureChange) {
        if let Some(cancel) = self.on_capture_change.get() {
            cancel(change);
        }
    }

    pub(crate) fn draft_editing(&self) -> bool {
        self.draft_editing.load(Ordering::Relaxed)
    }

    pub fn word_rules_open(&self) -> bool {
        self.word_rules_open.load(Ordering::Relaxed) || self.draft_editing()
    }

    pub(crate) fn set_draft_editing(&self, active: bool) {
        if !self.draft_editing.swap(active, Ordering::Relaxed) && active {
            self.cancel_capture(CaptureChange::Interrupt);
        }
    }

    pub fn set_word_rules_open(&self, open: bool) {
        self.word_rules_open.store(open, Ordering::Relaxed);
        if open {
            self.cancel_capture(CaptureChange::Interrupt);
        }
    }

    pub fn has_app_rules(&self) -> bool {
        let excluded = lock_forgiving(&self.excluded_apps);
        let layout = lock_forgiving(&self.layout_only_apps);
        !excluded.is_empty()
            || !layout.is_empty()
            || !lock_forgiving(&self.manual_only_apps).is_empty()
            || lock_forgiving(&self.paused_app).is_some()
    }

    pub fn paused_app(&self) -> Option<String> {
        lock_forgiving(&self.paused_app).clone()
    }

    pub fn pause_in_app(&self, app: &str) {
        if !app.trim().is_empty() {
            *lock_forgiving(&self.paused_app) = Some(app.to_lowercase());
            self.cancel_capture(CaptureChange::Interrupt);
        }
    }

    pub fn resume_app(&self) {
        *lock_forgiving(&self.paused_app) = None;
    }

    /// Only a positively identified external app can end the temporary pause.
    /// ReCast's controls and missing identity must not accidentally resume it.
    pub fn effective_app_mode(
        &self,
        app: Option<&str>,
        own_focus: bool,
    ) -> Option<crate::config::AppMode> {
        if self.word_rules_open() {
            return None;
        }
        {
            let mut paused = lock_forgiving(&self.paused_app);
            if let Some(id) = paused.as_ref() {
                if own_focus {
                    return None;
                }
                if app.filter(|app| !app.is_empty())?.to_lowercase() == *id {
                    return Some(crate::config::AppMode::Off);
                }
                *paused = None;
            }
        }
        self.app_mode(app)
    }

    pub fn app_mode(&self, app: Option<&str>) -> Option<crate::config::AppMode> {
        use crate::config::AppMode;
        let Some(app) = app.filter(|s| !s.is_empty()) else {
            return (!self.has_app_rules()).then_some(AppMode::Full);
        };
        let excluded = lock_forgiving(&self.excluded_apps);
        if !crate::config::app_allowed(&excluded, Some(app)) {
            return Some(AppMode::Off);
        }
        let layout = lock_forgiving(&self.layout_only_apps);
        let manual = lock_forgiving(&self.manual_only_apps);
        if layout.is_empty() && manual.is_empty() {
            return Some(AppMode::Full);
        }
        let app = app.to_lowercase();
        Some(if manual.contains(&app) {
            AppMode::ManualOnly
        } else if layout.contains(&app) {
            AppMode::LayoutOnly
        } else {
            AppMode::Full
        })
    }

    /// The enabled switch on its own, ignoring any running pause — what the
    /// menu's Enable/Disable item reflects.
    pub fn is_switched_on(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Flip the switch, and remember it: an app that forgets it was turned off
    /// every time the machine reboots is one the user has to turn off twice.
    pub fn set_enabled(&self, value: bool) -> Result<(), String> {
        self.enabled.store(value, Ordering::Relaxed);
        if !value {
            self.cancel_capture(CaptureChange::Interrupt);
        }
        self.resume();
        crate::prefs::save_enabled(value).map_err(|error| {
            format!("Could not save the correction switch. This change applies only to this session. {error}")
        })
    }

    /// Stop correcting for `how_long`, then carry on by itself.
    pub fn pause_for(&self, how_long: Duration) {
        if let Ok(mut until) = self.paused_until.lock() {
            *until = Some(Instant::now() + how_long);
        }
        self.cancel_capture(CaptureChange::Interrupt);
    }

    /// End a running pause early.
    pub fn resume(&self) {
        if let Ok(mut until) = self.paused_until.lock() {
            *until = None;
        }
    }

    pub fn pause_action(&self) -> PauseAction {
        PauseAction::from_remaining(self.pause_remaining())
    }

    /// How much of a pause is left, or `None` if none is running. Clears the
    /// pause once it has run out, so the state settles without a timer.
    pub fn pause_remaining(&self) -> Option<Duration> {
        let mut until = self.paused_until.lock().ok()?;
        let deadline = (*until)?;
        match deadline.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => Some(left),
            _ => {
                *until = None;
                None
            }
        }
    }

    /// Corrections that stuck — undone ones are taken back out (see
    /// [`record_undo`](Self::record_undo)).
    pub fn fixed_count(&self) -> u64 {
        self.fixed_count.load(Ordering::Relaxed)
    }

    /// Corrections taken back this session, across all kinds of edits.
    pub fn undo_count(&self) -> u64 {
        self.undo_count.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn record_fix(&self, from: &str, to: &str, kind: FixKind) {
        self.record_fix_with_details(from, to, kind, String::new(), None);
    }

    pub fn record_fix_with_details(
        &self,
        from: &str,
        to: &str,
        kind: FixKind,
        details: String,
        spelling_word: Option<&str>,
    ) {
        self.fixed_count.fetch_add(1, Ordering::Relaxed);
        if kind.uses_spelling() {
            self.spelling_count.fetch_add(1, Ordering::Relaxed);
        }
        self.live_log.correction(from, to, kind);
        if let Ok(mut log) = self.history.lock() {
            if log.len() == HISTORY_LEN {
                log.pop_back();
            }
            log.push_front(Correction {
                from: from.to_string(),
                spelling_word: spelling_word.map(str::to_owned),
                session_word: None,
                to: to.to_string(),
                kind,
                details,
                at: jiff::ZonedDateTime::now(),
                undone: false,
            });
        }
        crate::notify::first_correction_hint();
    }

    /// Cycling replaces the active offer. Returning from the original starts a new fix.
    pub fn record_suggestion(
        &self,
        from: &str,
        to: String,
        previous: Option<&str>,
        details: String,
    ) {
        if let Some(previous) = previous {
            if let Ok(mut history) = self.history.lock() {
                if let Some(last) = history.front_mut().filter(|last| {
                    !last.undone
                        && last.kind == FixKind::Complete
                        && last.from == from
                        && last.to == previous
                }) {
                    self.live_log.correction(previous, &to, FixKind::Complete);
                    last.to = to;
                    last.details = details;
                    return;
                }
            }
        }
        self.record_fix_with_details(from, &to, FixKind::Complete, details, None);
    }

    /// A fix was taken back by the undo gesture, so it stops counting as one —
    /// and is marked in the history rather than dropped from it, since "it
    /// changed this and I put it back" is exactly what the user is looking for
    /// when they go looking. Saturates at zero rather than wrapping: the
    /// counter is a tally the user reads, not an audit trail.
    pub fn record_undo(&self, session_word: Option<String>) {
        let mut count = self.fixed_count.load(Ordering::Relaxed);
        while count != 0 {
            match self.fixed_count.compare_exchange_weak(
                count,
                count - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => count = actual,
            }
        }
        self.undo_count.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut log) = self.history.lock() {
            if let Some(last) = log.iter_mut().find(|c| !c.undone) {
                last.undone = true;
                last.session_word = session_word;
                if last.kind.uses_spelling() {
                    self.spelling_undo_count.fetch_add(1, Ordering::Relaxed);
                }
                self.live_log.undo(&last.from, &last.to);
            }
        }
    }

    /// The recent corrections, newest first.
    pub fn history(&self) -> Vec<Correction> {
        self.history
            .lock()
            .map(|log| log.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn lock_history_for_test(&self) -> std::sync::MutexGuard<'_, VecDeque<Correction>> {
        self.history.lock().unwrap()
    }

    /// Only automatic spelling edits are evidence for changing sensitivity.
    pub fn tighten_hint(&self) -> Option<&'static str> {
        let undone = self.spelling_undo_count.load(Ordering::Relaxed);
        if undone < 5 || undone < self.spelling_count.load(Ordering::Relaxed).div_ceil(3) {
            return None;
        }
        let config = Config::global();
        (config.spell_enabled && config.spell_max_dist > 1).then_some(
            "Many spelling corrections taken back — try Conservative spelling in Settings",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control() -> AppControl {
        AppControl::new_for_test()
    }

    /// Stands in for the three platforms' `AppState`, which cannot be built in
    /// a test — they hold `evdev` and `rdev` key types and are only compiled on
    /// their own OS. The two fields below are the only ones the guard touches.
    #[derive(Default)]
    struct FakeState {
        replacing: bool,
        buffered: usize,
    }

    impl Replaceable for FakeState {
        fn set_replacing(&mut self, replacing: bool) {
            self.replacing = replacing;
        }
        fn clear_buffered(&mut self) {
            self.buffered = 0;
        }
    }

    #[test]
    fn a_panicking_replacement_still_opens_the_gates() {
        let state = Mutex::new(FakeState {
            replacing: true,
            buffered: 3,
        });
        let injecting = AtomicBool::new(true);

        // Exactly what the injection thread does, up to and including dying
        // partway through.
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _gate = ReplaceGuard::new(&state, Some(&injecting));
            panic!("injection blew up halfway through");
        }));
        assert!(died.is_err(), "the panic is the point of this test");

        // Before the guard, both of these stayed set: every later correction
        // returned early, and the listener discarded every key as its own.
        let st = lock_forgiving(&state);
        assert!(!st.replacing, "is_replacing left set — corrections wedged");
        assert_eq!(
            st.buffered, 0,
            "keys typed during a failed replacement kept"
        );
        assert!(
            !injecting.load(Ordering::Relaxed),
            "injecting left set — the keyboard would stop working entirely"
        );
    }

    #[test]
    fn the_gates_open_on_the_ordinary_path_too() {
        let state = Mutex::new(FakeState {
            replacing: true,
            buffered: 2,
        });
        let injecting = AtomicBool::new(true);
        {
            let _gate = ReplaceGuard::new(&state, Some(&injecting));
        }
        assert!(!lock_forgiving(&state).replacing);
        assert!(!injecting.load(Ordering::Relaxed));
    }

    #[test]
    fn finishing_under_the_state_lock_cannot_clear_the_next_replacement() {
        let state = Mutex::new(FakeState {
            replacing: true,
            buffered: 2,
        });
        let injecting = AtomicBool::new(true);
        let gate = ReplaceGuard::new(&state, Some(&injecting));
        {
            let mut st = lock_forgiving(&state);
            gate.finish(&mut st);
            assert!(!st.replacing);
            assert_eq!(st.buffered, 0);
            assert!(!injecting.load(Ordering::Relaxed));
            st.replacing = true;
            st.buffered = 1;
            injecting.store(true, Ordering::Relaxed);
        }
        assert!(lock_forgiving(&state).replacing);
        assert_eq!(lock_forgiving(&state).buffered, 1);
        assert!(injecting.load(Ordering::Relaxed));
    }

    #[test]
    fn a_poisoned_lock_is_still_usable() {
        let state = Mutex::new(FakeState::default());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut st = state.lock().unwrap();
            st.buffered = 9;
            panic!("die while holding the lock");
        }));
        assert!(state.is_poisoned(), "the panic should have poisoned it");
        // `lock().unwrap()` here is what used to take every keyboard thread
        // down, one keystroke at a time, after any single panic.
        assert_eq!(lock_forgiving(&state).buffered, 9);
    }

    #[test]
    fn the_history_keeps_both_words_and_the_pipeline() {
        let c = control();
        c.record_fix("recieve", "receive", FixKind::Spelling);
        let log = c.history();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].from, "recieve");
        assert_eq!(log[0].to, "receive");
        assert_eq!(log[0].kind, FixKind::Spelling);
        assert!(!log[0].undone);
    }

    #[test]
    fn newest_first() {
        let c = control();
        c.record_fix("a", "one", FixKind::Layout);
        c.record_fix("b", "two", FixKind::Layout);
        let log = c.history();
        assert_eq!(log[0].from, "b");
        assert_eq!(log[1].from, "a");
    }

    #[test]
    fn temporary_app_pause_matches_unicode_application_ids() {
        use crate::config::AppMode;

        let control = control();
        control.pause_in_app("Äpp.exe");
        assert_eq!(control.effective_app_mode(None, false), None);
        assert_eq!(control.effective_app_mode(Some("recast"), true), None);
        assert_eq!(
            control.effective_app_mode(Some("ÄPP.EXE"), false),
            Some(AppMode::Off)
        );
        assert_eq!(control.paused_app().as_deref(), Some("äpp.exe"));
        assert_eq!(
            control.effective_app_mode(Some("other.exe"), false),
            Some(AppMode::Full)
        );
        assert!(control.paused_app().is_none());
    }

    #[test]
    fn live_log_only_collects_during_explicit_session() {
        let log = LiveLog::new();
        log.correction("akuo", "שלום", FixKind::Layout);
        assert!(log.text().is_empty());

        log.start();
        log.correction("akuo", "שלום", FixKind::Layout);
        let issue = "Keyboard listener unavailable — check permissions and connected keyboards";
        log.observe_health(issue);
        log.observe_health(issue);
        log.observe_health("Text focus unavailable — click a text field");
        let lines = log.text();
        assert!(lines.contains("layout: \"akuo\" -> \"שלום\""));
        assert_eq!(lines.matches("Keyboard listener unavailable").count(), 1);
        assert!(!lines.contains("Issue cleared"));
        log.observe_health("Active · Full correction");
        assert!(log.text().contains("Issue cleared"));
        log.observe_health("Accessibility permission unavailable — relaunch ReCast");
        assert!(log.text().contains("Accessibility permission unavailable"));
        for mapping in [
            "Keyboard mapping unavailable or unsupported",
            "Unsupported keyboard mapping",
        ] {
            log.observe_health(mapping);
            log.observe_health(mapping);
            assert_eq!(log.text().matches(mapping).count(), 1);
        }

        log.stop();
        log.correction("after", "stopped", FixKind::Spelling);
        assert!(!log.text().contains("after"));
        log.start();
        assert!(log.text().is_empty());
        log.correction("new", "session", FixKind::Spelling);
        log.close();
        assert!(log.text().is_empty());
        assert!(!log.active());

        let control = control();
        control.live_log.start();
        control.record_fix("recieve", "receive", FixKind::Spelling);
        control.record_undo(None);
        let lines = control.live_log.text();
        assert!(lines.contains("spell: \"recieve\" -> \"receive\""));
        assert!(lines.contains("undo: \"receive\" -> \"recieve\""));
    }

    #[test]
    fn resuming_an_undo_uses_its_exact_key_and_preserves_other_words() {
        let control = control();
        let name = "MixedCaseResumeExample";
        crate::complete::suppress(name);
        crate::complete::suppress("OtherResumeExample");
        control.record_fix("(MixedCaseResumeExample!)", "example", FixKind::Spelling);
        control.record_undo(Some(name.into()));
        let item = &control.history()[0];
        assert_eq!(item.paused_word(), Some(name));
        item.resume_word();
        assert_eq!(item.paused_word(), None);
        assert!(crate::complete::suppressed("otherresumeexample"));
        assert!(control.history()[0].undone);
        assert_eq!((control.fixed_count(), control.undo_count()), (0, 1));
        crate::complete::resume_word("OtherResumeExample");
    }

    #[test]
    fn undo_takes_the_newest_surviving_correction_back() {
        let c = control();
        c.record_fix("a", "one", FixKind::Layout);
        c.record_fix("b", "two", FixKind::Layout);
        c.record_undo(None);
        assert!(c.history()[0].undone, "the newest one is the one on screen");
        assert!(!c.history()[1].undone);
        // A second undo can only be about the one before it — the newest is
        // already back to what the user typed.
        c.record_undo(None);
        assert!(c.history()[1].undone);
        assert_eq!(c.fixed_count(), 0);
        assert_eq!(c.undo_count(), 2);
    }

    #[test]
    fn the_fixed_tally_never_goes_below_zero() {
        let c = control();
        // A completion cycled back to the user's own text records an undo
        // without a fix ever having been counted.
        c.record_undo(None);
        assert_eq!(c.fixed_count(), 0);
        assert_eq!(c.undo_count(), 1);
    }

    #[test]
    fn the_history_is_bounded() {
        let c = control();
        for i in 0..HISTORY_LEN + 5 {
            c.record_fix(&format!("w{i}"), "fixed", FixKind::Spelling);
        }
        let log = c.history();
        assert_eq!(log.len(), HISTORY_LEN);
        assert_eq!(log[0].from, format!("w{}", HISTORY_LEN + 4));
    }

    #[test]
    fn the_tighten_hint_needs_a_floor_and_a_ratio() {
        let c = control();
        for kind in [FixKind::Layout, FixKind::Complete, FixKind::Abbreviation] {
            for _ in 0..5 {
                c.record_fix("x", "y", kind);
                c.record_undo(None);
            }
        }
        assert!(c.tighten_hint().is_none());
        assert_eq!(c.undo_count(), 15);
        for _ in 0..20 {
            c.record_fix("x", "y", FixKind::Complete);
        }
        for _ in 0..4 {
            c.record_fix("x", "y", FixKind::Spelling);
            c.record_undo(None);
        }
        assert!(
            c.tighten_hint().is_none(),
            "four undos is not a pattern yet"
        );

        c.record_fix("x", "y", FixKind::LayoutSpelling);
        c.record_undo(None);
        assert!(c.tighten_hint().is_some(), "five undos, none kept");

        for _ in 0..10 {
            c.record_fix("x", "y", FixKind::Spelling);
        }
        assert!(c.tighten_hint().is_some(), "five of fifteen");
        c.record_fix("x", "y", FixKind::Spelling);
        assert!(c.tighten_hint().is_none(), "five of sixteen");
    }

    #[test]
    fn pause_controls_keep_the_displayed_action_after_expiry() {
        let c = control();
        let pause = c.pause_action();
        pause.apply(&c);
        let resume = c.pause_action();
        assert_eq!(resume, PauseAction::Resume { minutes: 30 });
        let deadline = *c.paused_until.lock().unwrap();
        pause.apply(&c);
        assert_eq!(*c.paused_until.lock().unwrap(), deadline);
        *c.paused_until.lock().unwrap() = Some(Instant::now());
        assert!(c.is_enabled());
        resume.apply(&c);
        assert!(c.is_enabled());
    }

    #[test]
    fn pause_countdowns_round_up_only_partial_units() {
        for (left, minutes) in [
            (Duration::from_nanos(1), 1),
            (Duration::from_secs(60), 1),
            (Duration::from_millis(60_001), 2),
            (Duration::from_secs(1800), 30),
        ] {
            assert_eq!(
                PauseAction::from_remaining(Some(left)),
                PauseAction::Resume { minutes }
            );
        }
        assert_eq!(remaining_seconds(Duration::from_millis(1)), 1);
        assert_eq!(remaining_seconds(Duration::from_secs(60)), 60);
    }

    #[test]
    fn a_pause_expires_and_is_not_the_same_as_being_switched_off() {
        let c = control();
        c.pause_for(Duration::from_millis(40));
        assert!(!c.is_enabled(), "paused");
        assert!(c.is_switched_on(), "but not switched off");
        std::thread::sleep(Duration::from_millis(60));
        assert!(c.is_enabled(), "the pause runs out by itself");
        assert!(c.pause_remaining().is_none());
    }

    #[test]
    fn resuming_ends_a_pause_early() {
        let c = control();
        c.pause_for(Duration::from_secs(1800));
        assert!(c.pause_remaining().is_some());
        c.resume();
        assert!(c.is_enabled());
    }
}
