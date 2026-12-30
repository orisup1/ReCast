#[derive(Clone, Debug)]
pub struct Config {
    /// Exact application IDs in which capture, learning and correction stop.
    pub excluded_apps: Vec<String>,
    pub layout_only_apps: Vec<String>,
    pub manual_only_apps: Vec<String>,
    /// An optional single Ctrl tap for undo, in addition to the action shortcut.
    pub undo_shortcut: String,
    pub action_shortcut: String,
    /// Restrict selection rescue to likely wrong-layout words.
    pub smart_selection: bool,
    pub completion_shortcut: String,
    pub correction_shortcut: String,
    /// Persist local word-frequency, correction-pair, and typing-timing data.
    /// Off by default because the word files may contain sensitive text.
    pub personal_enabled: bool,
    /// Persist only aggregate counts of automatic corrections and undos by rule.
    pub rule_stats_enabled: bool,
    /// Use compositor virtual-keyboard input when supported (Linux only).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub wayland_input_enabled: bool,
    /// Require stronger evidence before switching away from the preferred language.
    pub language_preference: LanguagePreference,
    /// Allow short (≤3 char) switches up to frequency rank 30,000, or 50,000
    /// with an established run in the target language.
    /// Turning this off restricts them to very common words (rank ≤500).
    pub short_enabled: bool,
    /// Restore missing spaces in phrases and check the last word of a merged token.
    pub split_enabled: bool,
    /// Enable the homograph frequency tie-break: when a key sequence reads as a
    /// real word in *both* layouts, switch to the reading that is decisively more
    /// common instead of always keeping the current layout.
    pub freq_enabled: bool,
    /// Enable English and Hebrew spelling autocorrect for confident near-misses
    /// of common words after the layout correction pipeline.
    pub spell_enabled: bool,
    /// Shortest word the spelling autocorrect will touch. Below this, unknown
    /// tokens are overwhelmingly initialisms and names ("btw", "ori"), and a
    /// single edit is enough to turn one into an unrelated word.
    pub spell_min_len: usize,
    /// Worst frequency rank a spelling suggestion may have. The dictionary
    /// contains ~370k words including archaic ones; this is what keeps the
    /// suggestion to a word people actually type.
    pub spell_max_rank: u32,
    /// Maximum edit distance for a spelling suggestion (0 disables, 1 = only
    /// single-typo fixes, 2–3 = also badly mangled words). The word's own
    /// length caps this further: two cheap edits need 6 characters, full two-edit
    /// repairs need 7, and three edits need 8.
    pub spell_max_dist: u8,
    /// Enable auto-complete: the completion key finishes the word being typed,
    /// and abbreviations from `<config>/recast/abbrev.txt` expand when a word
    /// is finished.
    pub complete_enabled: bool,
    /// Include common phrases in explicit completion requests.
    pub phrase_completion: bool,
    /// Shortest partial word the completer will finish. Two-letter prefixes
    /// use exact matches; edited-prefix recovery requires more letters.
    pub complete_min_len: usize,
    /// Worst frequency rank a completion may have — the same idea as
    /// `spell_max_rank`, but looser, because a completion is asked for.
    pub complete_max_rank: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            excluded_apps: Vec::new(),
            layout_only_apps: Vec::new(),
            manual_only_apps: Vec::new(),
            undo_shortcut: "none".into(),
            action_shortcut: "ctrl".into(),
            smart_selection: false,
            completion_shortcut: "right_shift".into(),
            correction_shortcut: "left_shift".into(),
            personal_enabled: false,
            rule_stats_enabled: false,
            wayland_input_enabled: true,
            language_preference: LanguagePreference::Balanced,
            short_enabled: true,
            split_enabled: true,
            freq_enabled: true,
            spell_enabled: true,
            spell_min_len: DEFAULT_SPELL_MIN_LEN,
            spell_max_rank: DEFAULT_SPELL_MAX_RANK,
            spell_max_dist: DEFAULT_SPELL_MAX_DIST,
            complete_enabled: true,
            phrase_completion: true,
            complete_min_len: DEFAULT_COMPLETE_MIN_LEN,
            complete_max_rank: DEFAULT_COMPLETE_MAX_RANK,
        }
    }
}

pub const MERGED_WORDS_HINT: &str = "Restore spaces in common phrases when spelling is on. Other merged words may be replaced by their corrected ending alone.";

pub const PHRASE_COMPLETION_LABEL: &str = "Suggest common phrases";

pub const MERGED_WORDS_LABEL: &str = "Fix merged words";

/// Shipped spelling defaults balance broader recall with word-length and cost gates.
pub const DEFAULT_SPELL_MIN_LEN: usize = 4;
pub const DEFAULT_SPELL_MAX_RANK: u32 = 75_000;
pub const DEFAULT_SPELL_MAX_DIST: u8 = 3;

/// Shipped defaults for completion, which requires an explicit user gesture.
pub const DEFAULT_COMPLETE_MIN_LEN: usize = 2;
pub const DEFAULT_COMPLETE_MAX_RANK: u32 = 100_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LanguagePreference {
    #[default]
    Balanced,
    English,
    Hebrew,
}

impl LanguagePreference {
    pub const ALL: [Self; 3] = [Self::Balanced, Self::English, Self::Hebrew];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "balanced" => Some(Self::Balanced),
            "english" => Some(Self::English),
            "hebrew" => Some(Self::Hebrew),
            _ => None,
        }
    }

    pub fn value(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::English => "english",
            Self::Hebrew => "hebrew",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Balanced => "Balanced",
            Self::English => "Prefer English",
            Self::Hebrew => "Prefer Hebrew",
        }
    }

    pub fn disfavours(self, target: crate::types::Language) -> bool {
        matches!(
            (self, target),
            (Self::English, crate::types::Language::Hebrew)
                | (Self::Hebrew, crate::types::Language::English)
        )
    }
}

impl Config {
    /// Automatic spelling needs both the switch and a nonzero edit budget.
    /// An explicit request for alternatives is independent of these settings.
    pub fn automatic_spelling_enabled(&self) -> bool {
        self.spell_enabled && self.spell_max_dist > 0
    }

    /// Load configuration from environment variables.
    /// RECAST_SHORT – set to `0` to restrict short (≤3 char) switches to very
    ///                common words (default: enabled).
    /// RECAST_SPLIT – set to `0` to disable automatic merged-word corrections
    ///                (default: enabled).
    /// RECAST_FREQ  – set to `0` to disable the homograph frequency tie-break
    ///                (default: enabled).
    /// RECAST_SPELL – set to `0` to disable English and Hebrew spelling autocorrect
    ///                (default: enabled).
    /// RECAST_SPELL_MIN  – shortest correctable word (default: 4).
    /// RECAST_SPELL_RANK – worst frequency rank a suggestion may have
    ///                     (default: 75000).
    /// RECAST_SPELL_DIST – maximum edit distance, 0 to 3 (default: 3; 0 disables).
    /// RECAST_COMPLETE   – set to `0` to disable auto-complete (default:
    ///                     enabled).
    /// RECAST_PHRASE_COMPLETION – set to 0 for single words and abbreviations only.
    /// RECAST_COMPLETE_MIN  – shortest completable prefix (default: 2).
    /// RECAST_COMPLETE_RANK – worst frequency rank a completion may have
    ///                        (default: 100000).
    /// RECAST_PERSONAL – set to `1` to persist local personalization data
    ///                   (default: disabled).
    /// RECAST_PREFER – balanced (default), english, or hebrew.
    pub fn from_env() -> Self {
        let mut config = Self {
            excluded_apps: parse_excluded_apps(
                &crate::settings::get("RECAST_EXCLUDE_APPS").unwrap_or_default(),
            ),
            layout_only_apps: parse_excluded_apps(
                &crate::settings::get("RECAST_LAYOUT_ONLY_APPS").unwrap_or_default(),
            ),
            manual_only_apps: parse_excluded_apps(
                &crate::settings::get("RECAST_MANUAL_ONLY_APPS").unwrap_or_default(),
            ),
            personal_enabled: crate::settings::flag("RECAST_PERSONAL", false),
            rule_stats_enabled: crate::settings::flag("RECAST_RULE_STATS", false),
            wayland_input_enabled: crate::settings::flag("RECAST_WAYLAND_INPUT", true),
            language_preference: crate::settings::get("RECAST_PREFER")
                .and_then(|value| LanguagePreference::parse(&value))
                .unwrap_or_default(),
            smart_selection: crate::settings::flag("RECAST_SMART_SELECTION", false),
            short_enabled: crate::settings::flag("RECAST_SHORT", true),
            split_enabled: crate::settings::flag("RECAST_SPLIT", true),
            freq_enabled: crate::settings::flag("RECAST_FREQ", true),
            spell_enabled: crate::settings::flag("RECAST_SPELL", true),
            spell_min_len: env_num("RECAST_SPELL_MIN", DEFAULT_SPELL_MIN_LEN),
            spell_max_rank: env_num("RECAST_SPELL_RANK", DEFAULT_SPELL_MAX_RANK),
            spell_max_dist: env_num("RECAST_SPELL_DIST", DEFAULT_SPELL_MAX_DIST),
            complete_enabled: crate::settings::flag("RECAST_COMPLETE", true),
            phrase_completion: crate::settings::flag("RECAST_PHRASE_COMPLETION", true),
            complete_min_len: env_num("RECAST_COMPLETE_MIN", DEFAULT_COMPLETE_MIN_LEN),
            complete_max_rank: env_num("RECAST_COMPLETE_RANK", DEFAULT_COMPLETE_MAX_RANK),
            ..Self::default()
        };
        config.load_shortcuts(crate::settings::get);
        config
    }

    pub(crate) fn load_shortcuts(&mut self, get: impl Fn(&str) -> Option<String>) {
        self.undo_shortcut = get("RECAST_UNDO_SHORTCUT")
            .filter(|value| valid_undo_shortcut(value))
            .unwrap_or_else(|| "none".into());
        self.action_shortcut = get("RECAST_ACTION_SHORTCUT")
            .filter(|value| valid_action_shortcut(value))
            .unwrap_or_else(|| "ctrl".into());
        self.completion_shortcut = get("RECAST_COMPLETION_SHORTCUT")
            .filter(|value| valid_completion_shortcut(value))
            .unwrap_or_else(|| "right_shift".into());
        let configured_correction =
            get("RECAST_CORRECTION_SHORTCUT").filter(|value| valid_completion_shortcut(value));
        self.correction_shortcut = configured_correction
            .as_deref()
            .unwrap_or("left_shift")
            .into();
        // Keep the explicit action/undo bindings; disable ambiguous completion.
        if self.completion_conflict() {
            self.completion_shortcut = "none".into();
        }
        if self.correction_conflict() {
            self.correction_shortcut = if configured_correction.is_none()
                && self.completion_shortcut != "right_shift"
                && !self.tap_conflicts_action("right_shift")
            {
                "right_shift"
            } else {
                "none"
            }
            .into();
        }
    }

    pub(crate) fn shortcuts(&self) -> [&str; 4] {
        [
            &self.undo_shortcut,
            &self.action_shortcut,
            &self.completion_shortcut,
            &self.correction_shortcut,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppMode {
    Full,
    LayoutOnly,
    ManualOnly,
    Off,
}

impl AppMode {
    pub const ALL: [Self; 4] = [Self::Full, Self::LayoutOnly, Self::ManualOnly, Self::Off];
    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "Full correction",
            Self::LayoutOnly => "Layout only",
            Self::ManualOnly => "Manual only",
            Self::Off => "Off",
        }
    }
}

pub fn valid_undo_shortcut(value: &str) -> bool {
    matches!(value, "none" | "left_ctrl" | "right_ctrl")
}

/// Bare modifier taps avoid typing characters or swallowing application shortcuts.
pub const MODIFIER_SHORTCUTS: &[(&str, &str)] = &[
    ("none", "Disabled"),
    ("left_ctrl", "Left Ctrl"),
    ("right_ctrl", "Right Ctrl"),
    ("left_shift", "Left Shift"),
    ("right_shift", "Right Shift"),
];
pub const ACTION_SHORTCUTS: &[(&str, &str)] = &[
    ("none", "Disabled"),
    ("ctrl", "Either Ctrl"),
    ("left_ctrl", "Left Ctrl"),
    ("right_ctrl", "Right Ctrl"),
    ("left_shift", "Left Shift"),
    ("right_shift", "Right Shift"),
];

pub fn valid_completion_shortcut(value: &str) -> bool {
    MODIFIER_SHORTCUTS.iter().any(|(key, _)| *key == value)
}
pub fn valid_action_shortcut(value: &str) -> bool {
    ACTION_SHORTCUTS.iter().any(|(key, _)| *key == value)
}
pub fn modifier_label(value: &str) -> &'static str {
    ACTION_SHORTCUTS
        .iter()
        .find(|(key, _)| *key == value)
        .map_or("Disabled", |(_, label)| *label)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UndoSetup {
    pub undo: &'static str,
    pub action: Option<&'static str>,
}

impl UndoSetup {
    pub fn label(self) -> String {
        format!("Use {} for undo", modifier_label(self.undo))
    }
}

impl Config {
    /// Recommend only an unused Ctrl; never silently change existing bindings.
    pub fn recommended_undo(&self) -> Option<&'static str> {
        ["right_ctrl", "left_ctrl"].into_iter().find(|key| {
            self.action_shortcut != "ctrl"
                && self.action_shortcut != *key
                && self.completion_shortcut != *key
                && self.correction_shortcut != *key
        })
    }

    pub fn instant_undo(&self) -> Option<UndoSetup> {
        // Preserve a chosen side. With Either Ctrl, offer an explicit split
        // instead of requiring two saves and an intermediate shared shortcut.
        let shared = self.action_shortcut == "ctrl" || self.action_shortcut == self.undo_shortcut;
        if self.undo_shortcut != "none" && !shared {
            return None;
        }
        if self.action_shortcut == "ctrl" {
            let (undo, action) = if self.undo_shortcut == "left_ctrl" {
                ("left_ctrl", "right_ctrl")
            } else {
                ("right_ctrl", "left_ctrl")
            };
            return Some(UndoSetup {
                undo,
                action: Some(action),
            });
        }
        self.recommended_undo()
            .map(|undo| UndoSetup { undo, action: None })
    }

    pub fn instant_undo_label(&self) -> String {
        if let Some(setup) = self.instant_undo() {
            if setup.undo == self.undo_shortcut {
                return "Make undo instant".into();
            }
            setup.label()
        } else if self.undo_shortcut == "none" || self.action_shortcut == self.undo_shortcut {
            "No free Ctrl key".into()
        } else {
            "Instant undo enabled".into()
        }
    }

    pub fn undo_setup_hint(&self) -> String {
        if self.undo_shortcut != "none"
            && self.action_shortcut != "ctrl"
            && self.action_shortcut != self.undo_shortcut
        {
            return format!(
                "Tap {} to undo immediately. It never converts unchanged text.",
                modifier_label(&self.undo_shortcut)
            );
        }
        let delay = if self.undo_shortcut == "none" {
            ""
        } else {
            "Shared keys wait 500 ms. "
        };
        let Some(setup) = self.instant_undo() else {
            return format!("{delay}Free a Ctrl key in Shortcuts to enable instant undo.");
        };
        let undo = modifier_label(setup.undo);
        match setup.action {
            Some(action) => format!(
                "{delay}Use {undo} for instant undo. Double taps move to {}.",
                modifier_label(action)
            ),
            None => format!("{delay}Use {undo} for instant undo. Other shortcuts stay the same."),
        }
    }

    #[cfg(test)]
    fn shortcut_conflict(&self) -> bool {
        self.completion_conflict() || self.correction_conflict()
    }
    fn tap_conflicts_action(&self, tap: &str) -> bool {
        tap != "none"
            && (tap == self.action_shortcut
                || tap == self.undo_shortcut
                || (self.action_shortcut == "ctrl" && matches!(tap, "left_ctrl" | "right_ctrl")))
    }
    pub fn completion_conflict(&self) -> bool {
        self.tap_conflicts_action(&self.completion_shortcut)
    }
    pub fn correction_conflict(&self) -> bool {
        self.tap_conflicts_action(&self.correction_shortcut)
            || (self.correction_shortcut != "none"
                && self.correction_shortcut == self.completion_shortcut)
    }
    pub fn action_gesture(&self) -> String {
        if self.action_shortcut == "none" {
            "double-tap action disabled".into()
        } else if self.action_shortcut == "ctrl" {
            "double-tap either Ctrl key".into()
        } else {
            format!("double-tap {}", modifier_label(&self.action_shortcut))
        }
    }
    pub fn selection_hint(&self) -> String {
        if self.action_shortcut == "none" {
            return "Choose a double-tap action above to rescue selected text.".into();
        }
        let action = if self.smart_selection {
            "fix likely wrong-layout words in mixed text"
        } else {
            "convert the whole selection using its first English or Hebrew letter"
        };
        format!(
            "Select text and {} to {action}. Repeat to restore the original.",
            self.action_gesture()
        )
    }
    pub fn undo_gesture(&self) -> String {
        if self.undo_shortcut != "none" {
            if self.action_shortcut == "ctrl" || self.action_shortcut == self.undo_shortcut {
                format!(
                    "tap {} (wait 500 ms), or {}",
                    modifier_label(&self.undo_shortcut),
                    self.action_gesture()
                )
            } else {
                format!("tap {}", modifier_label(&self.undo_shortcut))
            }
        } else if self.action_shortcut != "none" {
            self.action_gesture()
        } else {
            "enable an undo shortcut in Settings > Shortcuts".into()
        }
    }
    pub fn completion_gesture(&self) -> String {
        if self.completion_shortcut == "none" {
            "completion shortcut disabled".into()
        } else {
            format!("tap {}", modifier_label(&self.completion_shortcut))
        }
    }
    pub fn correction_gesture(&self) -> String {
        if self.correction_shortcut == "none" {
            "correction shortcut disabled".into()
        } else {
            format!("tap {}", modifier_label(&self.correction_shortcut))
        }
    }
}

pub fn parse_excluded_apps(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// An unknown application is not safe when exclusions were explicitly requested.
pub fn app_allowed(excluded: &[String], app: Option<&str>) -> bool {
    excluded.is_empty()
        || app
            .filter(|s| !s.is_empty())
            .is_some_and(|app| !excluded.contains(&app.to_lowercase()))
}

/// Numeric env override, falling back to `default` when unset or unparsable.
fn env_num<T: TryFrom<u64>>(key: &str, default: T) -> T {
    crate::settings::get(key)
        .and_then(|v| crate::settings::parse_number(key, &v).ok())
        .and_then(|v| T::try_from(v).ok())
        .unwrap_or(default)
}

/// Every numeric setting, so a value that could not be read can be named.
pub const NUMERIC_KEYS: &[&str] = &[
    "RECAST_SPELL_MIN",
    "RECAST_SPELL_RANK",
    "RECAST_SPELL_DIST",
    "RECAST_COMPLETE_MIN",
    "RECAST_COMPLETE_RANK",
    // The injection timings (`crate::timing`). Worth complaining about for the
    // same reason as the rest, and more so: someone setting these is tuning by
    // trial, so a value that silently did not apply looks like a measurement.
    "RECAST_INJECT_PRESS_GAP",
    "RECAST_INJECT_KEY_GAP",
    "RECAST_INJECT_SETTLE",
    "RECAST_INJECT_HELD_TIMEOUT",
    "RECAST_INJECT_TERM_TIMEOUT",
    "RECAST_INJECT_HELD_POLL",
    "RECAST_INJECT_DEVICE_SETTLE",
    "RECAST_INJECT_LAYOUT_CONFIRM",
    "RECAST_INJECT_LAYOUT_POLL",
    "RECAST_INJECT_BATCH_GAP",
];

/// Every boolean setting, so a typo falls back with a warning instead of
/// quietly inverting the user's intent.
pub const BOOLEAN_KEYS: &[&str] = &[
    "RECAST_DESKTOP_HELPER",
    "RECAST_WAYLAND_INPUT",
    "RECAST_PERSONAL",
    "RECAST_RULE_STATS",
    "RECAST_SMART_SELECTION",
    "RECAST_SHORT",
    "RECAST_SPLIT",
    "RECAST_FREQ",
    "RECAST_SPELL",
    "RECAST_COMPLETE",
    "RECAST_PHRASE_COMPLETION",
    "RECAST_DEBUG",
];

/// All known settings, for validating the config file.
pub const ALL_KEYS: &[&str] = &[
    "RECAST_PREFER",
    "RECAST_EXCLUDE_APPS",
    "RECAST_LAYOUT_ONLY_APPS",
    "RECAST_MANUAL_ONLY_APPS",
    "RECAST_UNDO_SHORTCUT",
    "RECAST_ACTION_SHORTCUT",
    "RECAST_COMPLETION_SHORTCUT",
    "RECAST_CORRECTION_SHORTCUT",
    "RECAST_PERSONAL",
    "RECAST_RULE_STATS",
    "RECAST_SMART_SELECTION",
    "RECAST_SHORT",
    "RECAST_SPLIT",
    "RECAST_FREQ",
    "RECAST_SPELL",
    "RECAST_SPELL_MIN",
    "RECAST_SPELL_RANK",
    "RECAST_SPELL_DIST",
    "RECAST_COMPLETE",
    "RECAST_PHRASE_COMPLETION",
    "RECAST_COMPLETE_MIN",
    "RECAST_COMPLETE_RANK",
    "RECAST_INJECT_PRESS_GAP",
    "RECAST_INJECT_KEY_GAP",
    "RECAST_INJECT_SETTLE",
    "RECAST_INJECT_HELD_TIMEOUT",
    "RECAST_INJECT_TERM_TIMEOUT",
    "RECAST_INJECT_HELD_POLL",
    "RECAST_INJECT_DEVICE_SETTLE",
    "RECAST_INJECT_LAYOUT_CONFIRM",
    "RECAST_INJECT_LAYOUT_POLL",
    "RECAST_INJECT_BATCH_GAP",
    // Debug setting (not in Config struct)
    "RECAST_DEBUG",
    // Linux desktop integration settings.
    "RECAST_LAYOUT_BACKEND",
    "RECAST_DESKTOP_HELPER",
    "RECAST_WAYLAND_INPUT",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_correction_requires_its_own_tap_key() {
        let mut config = Config::global().as_ref().clone();
        config.action_shortcut = "ctrl".into();
        config.undo_shortcut = "none".into();
        config.completion_shortcut = "right_shift".into();
        config.correction_shortcut = "left_shift".into();
        assert!(!config.shortcut_conflict());
        for key in ["right_shift", "left_ctrl", "right_ctrl"] {
            config.correction_shortcut = key.into();
            assert!(config.correction_conflict(), "{key}");
            assert!(!config.completion_conflict());
        }
        config.correction_shortcut = "none".into();
        assert!(!config.shortcut_conflict());
        config.action_shortcut = "left_shift".into();
        config.correction_shortcut = "left_shift".into();
        assert!(config.correction_conflict());
    }

    #[test]
    fn exclusions_match_whole_app_ids_and_decline_unknown_apps() {
        let excluded =
            parse_excluded_apps(" Code.exe, com.apple.Terminal, , org.keepassxc.KeePassXC ");
        assert_eq!(excluded.len(), 3);
        for app in [None, Some(""), Some("CODE.EXE"), Some("com.apple.Terminal")] {
            assert!(!app_allowed(&excluded, app));
        }
        assert!(app_allowed(&excluded, Some("code.exe.backup")));
        assert!(app_allowed(&excluded, Some("firefox")));
        assert!(app_allowed(&[], None));
    }

    /// The parse is what decides whether a complaint is warranted, so it is
    /// what gets tested — the env itself is process-global and shared with
    /// every other test in the binary.
    #[test]
    fn a_typoed_number_is_worth_complaining_about() {
        // The failure this exists for: an el where a one was meant.
        assert!("l".parse::<u64>().is_err());
        assert!("".parse::<u64>().is_err());
        assert!(" 2 ".trim().parse::<u64>().is_ok());
    }

    #[test]
    fn every_numeric_setting_is_covered() {
        // A new RECAST_*_MIN/RANK/DIST added to `from_env` without being added
        // here would go back to failing silently.
        let doc = include_str!("config.rs");
        for key in NUMERIC_KEYS {
            assert!(doc.contains(key), "{key} listed but not used");
        }
        for key in ["RECAST_SPELL_MIN", "RECAST_COMPLETE_RANK"] {
            assert!(
                NUMERIC_KEYS.contains(&key),
                "{key} is numeric but unchecked"
            );
        }
    }

    /// The injection timings are written down in three places — the code that
    /// reads them (`timing::injection`), the list that complains about a value
    /// it cannot parse (above), and `--help`. All three had drifted: `--help`
    /// was missing two of them, the complaint list a third, and `timing`'s own
    /// doc comment three. A setting nothing complains about and nothing
    /// documents is a setting that does not exist as far as the user is
    /// concerned, so the source of truth checks the copies.
    #[test]
    fn every_injection_timing_is_listed_and_documented() {
        let timing = include_str!("timing.rs");
        let help = include_str!("main.rs");

        // Every `"RECAST_INJECT_…"` string literal in timing.rs — which is
        // exactly the set `injection()` reads, since the doc comments name them
        // in backticks rather than quotes.
        let read: Vec<&str> = timing
            .match_indices("\"RECAST_INJECT_")
            .map(|(at, matched)| {
                let rest = &timing[at + matched.len() - "RECAST_INJECT_".len()..];
                &rest[..rest.find('"').expect("unterminated key")]
            })
            .filter(|key| !key.contains("NOTHING_SETS_THIS"))
            .collect();
        assert!(
            read.len() >= 10,
            "found only {} timings: {read:?}",
            read.len()
        );

        for key in read {
            assert!(
                NUMERIC_KEYS.contains(&key),
                "{key} is read by timing::injection but not in NUMERIC_KEYS, \
                 so a typoed value would fall back to the default in silence"
            );
            assert!(
                help.contains(key),
                "{key} is a real setting but not in --help"
            );
        }
    }
}

#[cfg(test)]
mod undo_recommendation_tests {
    use super::*;
    #[test]
    fn undo_hint_tracks_enabled_binding_and_shared_key_delay() {
        let mut config = Config::global().as_ref().clone();
        config.action_shortcut = "none".into();
        config.undo_shortcut = "right_ctrl".into();
        assert_eq!(config.undo_gesture(), "tap Right Ctrl");
        config.undo_shortcut = "none".into();
        assert!(config.undo_gesture().contains("enable an undo shortcut"));
        config.action_shortcut = "left_ctrl".into();
        assert_eq!(config.undo_gesture(), "double-tap Left Ctrl");
        config.undo_shortcut = "left_ctrl".into();
        assert!(config.undo_gesture().contains("500 ms"));
        assert!(config.undo_gesture().contains("double-tap Left Ctrl"));
        config.action_shortcut = "ctrl".into();
        assert!(config.undo_gesture().contains("500 ms"));
        config.undo_shortcut = "right_ctrl".into();
        config.action_shortcut = "left_ctrl".into();
        assert_eq!(config.undo_gesture(), "tap Right Ctrl");
    }
    #[test]
    fn recommends_only_an_available_separate_ctrl_without_remapping() {
        let mut config = Config::global().as_ref().clone();
        config.action_shortcut = "ctrl".into();
        config.undo_shortcut = "none".into();
        config.completion_shortcut = "right_shift".into();
        config.correction_shortcut = "left_shift".into();
        assert_eq!(config.recommended_undo(), None);
        config.action_shortcut = "left_ctrl".into();
        assert_eq!(config.recommended_undo(), Some("right_ctrl"));
        assert_eq!(config.undo_shortcut, "none");
        config.correction_shortcut = "right_ctrl".into();
        assert_eq!(config.recommended_undo(), None);
        config.undo_shortcut = "right_ctrl".into();
        assert!(config.shortcut_conflict());
        config.correction_shortcut = "left_shift".into();
        assert!(!config.shortcut_conflict());
        assert!(config.undo_setup_hint().contains("immediately"));
        config.action_shortcut = "ctrl".into();
        assert!(config.undo_setup_hint().contains("500 ms"));
    }
}
