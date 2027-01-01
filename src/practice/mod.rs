//! A live exercise in ReCast's own text field. The regular engine does the work.

use crate::config::Config;
use crate::types::{AppControl, FixKind};
use std::sync::atomic::Ordering;

pub fn opened(control: &AppControl) {
    control.practice_stage.store(0, Ordering::Relaxed);
    control.practice_open.store(true, Ordering::Relaxed);
}

pub fn shortcut_label(value: &str) -> &'static str {
    match value {
        "left_ctrl" => "Undo only: tap Left Ctrl",
        "right_ctrl" => "Undo only: tap Right Ctrl",
        _ => "Undo-only shortcut disabled",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    Enable,
    Resume,
    ResumeExample,
    Complete,
}

impl Recovery {
    pub fn label(self) -> &'static str {
        match self {
            Self::Enable => "Enable correction",
            Self::Resume => "Resume correction",
            Self::ResumeExample => "Resume akuo",
            Self::Complete => "Enable completion",
        }
    }

    pub fn apply(self, control: &AppControl) -> Result<(), String> {
        match self {
            Self::Enable => return control.set_enabled(true),
            Self::Resume => control.resume(),
            Self::ResumeExample => crate::complete::resume_word("akuo"),
            Self::Complete => return crate::settings::set_live(control, "complete", "true"),
        }
        Ok(())
    }
}

pub struct Step {
    pub title: &'static str,
    pub instruction: String,
    pub tip: &'static str,
    pub accepts_input: bool,
    pub recovery: Option<Recovery>,
}

fn example(minimum: usize) -> Option<(&'static str, &'static str)> {
    let length = minimum.max(4);
    ["keyboard", "communication", "counterintelligence"]
        .into_iter()
        .find(|word| word.len() > length)
        .map(|word| (&word[..length], word))
}

pub fn step(control: &AppControl, config: &Config) -> Step {
    let stage = control.practice_stage.load(Ordering::Relaxed);
    let title = match stage {
        0 => "1 of 3    Fix the layout",
        1 => "2 of 3    Undo the change",
        2 => "3 of 3    Finish a word",
        _ => "Ready to type",
    };
    let blocked = |message: &str, recovery| Step {
        title,
        instruction: message.to_owned(),
        tip: "You can leave practice and come back at any time.",
        accepts_input: false,
        recovery,
    };
    if stage >= 3 {
        return Step {
            title,
            instruction: "You corrected a word, took it back and completed another. Choose Done to keep typing in your apps.".into(),
            tip: "Hold Shift and press Space to keep a word exactly as typed, just once.",
            accepts_input: false,
            recovery: None,
        };
    }
    if !control.is_switched_on() {
        return blocked(
            "Correction is off. Enabling it also turns it on in your apps.",
            Some(Recovery::Enable),
        );
    }
    if control.pause_remaining().is_some() {
        return blocked(
            "Correction is paused. Resume now or wait for the pause to end.",
            Some(Recovery::Resume),
        );
    }
    if control.draft_editing() {
        return blocked("Leave the draft editor to resume practice.", None);
    }
    if control.word_rules_open() {
        return blocked("Save or cancel the word editor to resume practice.", None);
    }
    if stage <= 1 && config.action_shortcut == "none" && config.undo_shortcut == "none" {
        return blocked("Set up undo before you start. Choose a Ctrl key here or assign a double tap in Settings > Shortcuts.", None);
    }
    let (instruction, tip) = match stage {
        0 if crate::complete::suppressed("akuo") => return blocked(
            "An earlier undo paused akuo. Resume this word to try again. Saved rules stay unchanged.", Some(Recovery::ResumeExample)),
        0 => ("With your English keyboard, type akuo and press Space.".into(),
            "Watch for שלום and a switch to Hebrew. Keep the cursor here for undo."),
        1 if config.undo_shortcut == "none" => (format!("To restore akuo, {}.", config.undo_gesture()),
            "The first tap can preview akuo in amber. Tap again within half a second to undo."),
        1 => (format!("To restore akuo, {}.", config.undo_gesture()),
            "Undo switches back to English. If you moved the cursor, choose Start over."),
        _ if !config.complete_enabled => return blocked(
            "Completion is off. Enabling it also turns on abbreviations in your apps.", Some(Recovery::Complete)),
        _ if config.completion_shortcut == "none" => return blocked(
            "Assign a completion key in Settings > Shortcuts to try the last step.", None),
        _ => {
            let Some((prefix, target)) = example(config.complete_min_len) else {
                return blocked("Your completion minimum exceeds the examples. Finish here or lower complete_min in config.toml and restart.", None);
            };
            let gesture = config.completion_gesture();
            if cfg!(target_os = "macos") {
                (format!("After the space, type {prefix}, then {gesture}. Press Space to accept {target}."),
                    "Tap again to browse. Escape dismisses the choices.")
            } else {
                (format!("After the space, type {prefix}, then {gesture} to complete {target}."),
                    "Tap again to cycle through suggestions and your original text.")
            }
        }
    };
    Step {
        title,
        instruction,
        tip,
        accepts_input: true,
        recovery: None,
    }
}

pub fn fixed(control: &AppControl, from: &str, to: &str, kind: FixKind) {
    let (old, next) = match (from, to, kind) {
        ("akuo", "שלום", FixKind::Layout) => (0, 1),
        ("שלום", "akuo", FixKind::Layout) => (1, 2),
        (_, _, FixKind::Complete)
            if example(Config::global().complete_min_len) == Some((from, to)) =>
        {
            (2, 3)
        }
        _ => return,
    };
    let _ =
        control
            .practice_stage
            .compare_exchange(old, next, Ordering::Relaxed, Ordering::Relaxed);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod native;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn practice_progress_requires_the_actual_operations_in_order() {
        let control = AppControl::new_for_test();
        let config = Config::default();
        let instruction = || step(&control, &config).instruction;
        assert!(instruction().contains("type akuo"));
        assert!(!instruction().contains("type keyb"));
        fixed(&control, "keyb", "keyboard", FixKind::Complete);
        assert_eq!(control.practice_stage.load(Ordering::Relaxed), 0);
        fixed(&control, "akuo", "שלום", FixKind::Layout);
        assert!(instruction().contains("restore akuo"));
        assert!(step(&control, &config).tip.contains("preview akuo"));
        let single = Config {
            undo_shortcut: "right_ctrl".into(),
            ..Default::default()
        };
        assert!(!step(&control, &single).tip.contains("preview"));
        fixed(&control, "שלום", "akuo", FixKind::Layout);
        assert!(instruction().contains("type keyb"));
        assert!(!instruction().contains("delete"));
        fixed(&control, "keyb", "keyboard", FixKind::Complete);
        assert_eq!(control.practice_stage.load(Ordering::Relaxed), 3);
        assert!(instruction().contains("Done"));
        assert_eq!(control.fixed_count(), 0);
    }

    #[test]
    fn practice_targets_are_first_choices_in_the_shipped_dictionary() {
        use crate::dictionary::{en_dict, en_freq};
        for minimum in 4..=18 {
            let (prefix, target) = example(minimum).unwrap();
            let offers = crate::complete::completions(prefix, en_dict(), en_freq());
            assert_eq!(offers.first().map(String::as_str), Some(target), "{prefix}");
        }
    }

    #[test]
    fn practice_adapts_to_settings_without_changing_them() {
        let control = AppControl::new_for_test();
        control.practice_stage.store(2, Ordering::Relaxed);
        let mut config = Config {
            complete_min_len: 6,
            completion_shortcut: "left_shift".into(),
            ..Config::default()
        };
        let lesson = step(&control, &config);
        assert!(lesson
            .instruction
            .contains("type keyboa, then tap Left Shift"));
        assert!(lesson.accepts_input);
        config.completion_shortcut = "none".into();
        assert!(!step(&control, &config).accepts_input);
        config.complete_enabled = false;
        assert_eq!(step(&control, &config).recovery, Some(Recovery::Complete));
        control.pause_for(std::time::Duration::from_secs(60));
        assert_eq!(step(&control, &config).recovery, Some(Recovery::Resume));
        assert_eq!(example(usize::MAX), None);
    }
}
