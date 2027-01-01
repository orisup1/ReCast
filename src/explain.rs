//! Offline correction and completion previews. Only the supplied text is inspected.

use crate::complete::PhraseContext;
use crate::dictionary::{self, Fix, History, Run};
use crate::types::Language;

const MAX_CONTEXT_WORDS: usize = 16;

#[derive(Clone, Copy)]
pub enum Example {
    Correction(&'static str),
    Completion(&'static str),
}

impl Example {
    fn word(self) -> &'static str {
        match self {
            Self::Correction(word) | Self::Completion(word) => word,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Correction(word) => word.to_owned(),
            Self::Completion(word) => format!("{word} · Complete after Space"),
        }
    }
}

pub const EXAMPLES: &[Example] = &[
    Example::Correction("recieve"),
    Example::Correction("xocmputer"),
    Example::Correction("akuo"),
    Example::Correction("thbyrbhy"),
    Example::Correction("תודדה"),
    Example::Completion("good"),
    Example::Completion("תודה"),
    Example::Correction("goodmorning"),
    Example::Correction("תודהרבה"),
    Example::Correction("howareyou"),
    Example::Correction("forthefirsttime"),
    Example::Correction("akuoguko"),
];

pub fn example_is_hebrew(index: usize) -> bool {
    EXAMPLES
        .get(index)
        .is_some_and(|example| example.word().chars().any(|c| ('א'..='ת').contains(&c)))
}

fn completion_page(
    word: &str,
    layout: Language,
    context: Option<&str>,
    finished: bool,
) -> Result<Vec<(String, Language)>, String> {
    let mut phrase = context.map_or_else(PhraseContext::default, |text| preceding_context(text).0);
    if finished {
        phrase.observe(word, false);
    }
    let before = context
        .unwrap_or_default()
        .rsplit(['\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}'])
        .next()
        .unwrap_or_default();
    crate::platform::engine::preview_completions(word, layout, &phrase, before, finished)
}

fn example_result(example: Example, layout: Language) -> Result<String, String> {
    let word = example.word();
    if matches!(example, Example::Completion(_)) {
        let config = crate::config::Config::global();
        if !config.complete_enabled {
            return Ok("Word completion is off.".into());
        }
        if config.completion_shortcut == "none" {
            return Ok("Assign a completion key in Shortcuts to try this example.".into());
        }
        let choices = completion_page(word, layout, None, true)?;
        if choices.is_empty() {
            return Ok("No completion choices for this example.".into());
        }
        let choices = choices
            .iter()
            .map(|(text, _)| {
                // A configured expansion can be much longer than the example field.
                let mut chars = text.chars().filter(|&c| !crate::types::hidden_control(c));
                let mut label: String = chars.by_ref().take(28).collect();
                if chars.next().is_some() {
                    label.push('…');
                }
                format!("\u{2068}{label}\u{2069}")
            })
            .collect::<Vec<_>>()
            .join("  ·  ");
        return Ok(format!(
            "After \u{2068}{word}\u{2069} and Space, {}.\n{choices}",
            config.completion_gesture()
        ));
    }
    let (after, reason, _) = preview(word, layout, None)?;
    if after == word {
        Ok(format!("Unchanged · \u{2068}{word}\u{2069}\n{reason}"))
    } else {
        Ok(format!(
            "\u{2068}{word}\u{2069} becomes \u{2068}{after}\u{2069}\n{reason}"
        ))
    }
}

/// Keep the dictionary off the UI thread. A newer selection replaces the
/// receiver, so a late worker can never overwrite the newly selected example.
#[derive(Default)]
pub struct LivePreview {
    pub text: String,
    request: Option<(usize, bool, std::sync::Arc<crate::config::Config>)>,
    pending: Option<std::sync::mpsc::Receiver<String>>,
}

impl LivePreview {
    pub fn update(
        &mut self,
        index: usize,
        hebrew: bool,
        config: &std::sync::Arc<crate::config::Config>,
        wake: impl FnOnce() + Send + 'static,
    ) {
        use std::sync::{mpsc, Arc};
        if !self
            .request
            .as_ref()
            .is_some_and(|(i, h, old)| (*i, *h) == (index, hebrew) && Arc::ptr_eq(old, config))
        {
            self.request = Some((index, hebrew, Arc::clone(config)));
            let example = EXAMPLES.get(index).copied().unwrap_or(EXAMPLES[0]);
            let layout = if hebrew {
                Language::Hebrew
            } else {
                Language::English
            };
            let (send, receive) = mpsc::channel();
            self.pending = Some(receive);
            self.text = "Checking example…".into();
            let _ = std::thread::Builder::new().spawn(move || {
                let result = example_result(example, layout).unwrap_or_else(|error| error);
                if send.send(result).is_ok() {
                    wake();
                }
            });
        }
        if let Some(receive) = &self.pending {
            match receive.try_recv() {
                Ok(result) => self.text = result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.text = "Preview unavailable.".into(),
            }
            self.pending = None;
        }
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut word = None;
    let mut completion = false;
    let mut finished = false;
    let mut layout = None;
    let mut context = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            option
                if word.is_none()
                    && (option.starts_with("--explain=") || option.starts_with("--complete=")) =>
            {
                completion = option.starts_with("--complete=");
                word = option.split_once('=').map(|(_, text)| text);
            }
            "--explain" | "--complete" if word.is_none() => {
                completion = arg == "--complete";
                word = Some(
                    args.next()
                        .map(String::as_str)
                        .filter(|value| !value.starts_with("--"))
                        .ok_or_else(|| format!("{arg} requires a word"))?,
                );
            }
            "--after-space" if !finished => finished = true,
            "--layout" if layout.is_none() => {
                layout = Some(
                    args.next()
                        .filter(|value| !value.starts_with("--"))
                        .ok_or("--layout requires en|he")?,
                );
            }
            "--context" if context.is_none() => {
                context = Some(
                    args.next()
                        .filter(|value| !value.starts_with("--"))
                        .ok_or("--context requires preceding visible words")?,
                );
            }
            _ => return Err(format!("Unexpected preview option: {arg}")),
        }
    }
    let word = word.ok_or("Supply --explain WORD or --complete WORD with --layout en|he")?;
    if finished && !completion {
        return Err("--after-space requires --complete".into());
    }
    let current = match layout.map(String::as_str) {
        Some("en") => Language::English,
        Some("he") => Language::Hebrew,
        _ if completion => return Err("--complete requires --layout en|he".into()),
        _ => return Err("--explain requires --layout en|he".into()),
    };
    if word.is_empty() || word.chars().any(char::is_whitespace) {
        return Err("Supply one non-empty word, optionally with trailing punctuation".into());
    }
    if word.chars().count() > crate::types::MAX_WORD_KEYS {
        return Err(format!(
            "Live correction skips words longer than {} keys",
            crate::types::MAX_WORD_KEYS
        ));
    }
    if context.is_some_and(|text| text.split_whitespace().count() > MAX_CONTEXT_WORDS) {
        return Err(format!(
            "--context accepts at most {MAX_CONTEXT_WORDS} preceding words"
        ));
    }
    crate::require_readable_config();
    crate::config::Config::update_live(|cfg| *cfg = crate::config::Config::from_env());
    for complaint in crate::settings::complaints(
        crate::config::NUMERIC_KEYS,
        crate::config::BOOLEAN_KEYS,
        crate::config::ALL_KEYS,
    ) {
        eprintln!("{complaint}");
    }
    if completion {
        let choices = completion_page(word, current, context.map(String::as_str), finished)?;
        let position = if finished {
            "after Space"
        } else {
            "before Space"
        };
        println!("Completions for {word:?} in {current:?} {position}");
        if !crate::config::Config::global().complete_enabled {
            println!("Word completion is off.");
        } else if choices.is_empty() {
            println!("No suggestions.");
        } else {
            for (i, (choice, lang)) in choices.iter().enumerate() {
                println!("{}. {choice:?} ({lang:?})", i + 1);
            }
            println!("Original: {word:?}");
        }
        return Ok(());
    }
    let (after, reason, details) = preview(word, current, context.map(String::as_str))?;
    println!(
        "Input: {word:?}\nLayout: {}\nReplacement: {after:?}\nReason: {}",
        layout.unwrap(),
        reason
    );
    if let Some(context) = context {
        println!("Context: {context:?}");
    }
    println!("Details:\n{details}");
    if context.is_some() {
        println!("Preview uses this invocation's settings, saved lists, and supplied prior words, without live app checks.");
    } else {
        println!("Preview uses this invocation's settings and saved lists, without prior words or live app checks.");
    }
    println!(
        "No text is injected or learned; supplied context stays in memory for this invocation."
    );
    Ok(())
}

/// Uses current settings without injecting text, switching layouts, or learning.
pub fn preview(
    word: &str,
    current: Language,
    context: Option<&str>,
) -> Result<(String, String, String), String> {
    if word.is_empty()
        || word.chars().any(char::is_whitespace)
        || word.chars().count() > crate::types::MAX_WORD_KEYS
    {
        return Err("Enter one word, optionally with trailing punctuation.".into());
    }
    let (phrase, run) = context.map_or_else(
        || (PhraseContext::default(), Run::default()),
        preceding_context,
    );
    let result = decision(word, current, run, context.map(|_| &phrase))?;
    Ok((result.after, result.reason.to_string(), result.details))
}

pub(crate) struct Decision {
    pub after: String,
    pub rule: Option<&'static str>,
    reason: &'static str,
    details: String,
}

/// Pure planner shared by single-word preview and whole-draft review.
pub(crate) fn decision(
    word: &str,
    current: Language,
    run: Run,
    phrase: Option<&PhraseContext>,
) -> Result<Decision, String> {
    let keys: Vec<_> = word
        .chars()
        .map(|c| {
            readings_for_layout(c, current)
                .ok_or_else(|| format!("Unsupported character {c:?} for this layout"))
        })
        .collect::<Result<_, _>>()?;
    let result = dictionary::check_and_correct_in_context(
        &keys,
        |k| Some(k.0),
        |k| Some(k.1),
        |k| k.2,
        run,
        dictionary::en_dict(),
        dictionary::he_dict(),
        Some(current),
        false,
        phrase,
        |_| crate::layout::LayoutSwitch::Switched,
    );
    let after = match result.fix {
        None => word.to_string(),
        Some(Fix::Layout { start, text, .. }) => {
            word.chars().take(start).collect::<String>() + &text
        }
        Some(
            Fix::Spelling { text, .. }
            | Fix::LayoutSpelling { text, .. }
            | Fix::Suffix { text, .. },
        ) => text,
    };
    Ok(Decision {
        after,
        rule: result.rule,
        reason: result.reason,
        details: result.details,
    })
}

fn preceding_context(text: &str) -> (PhraseContext, Run) {
    let mut phrase = PhraseContext::default();
    let mut history = History::default();
    for part in text.split_inclusive(char::is_whitespace) {
        let word = part.trim_end_matches(char::is_whitespace);
        if !word.is_empty() {
            phrase.observe(word, false);
            // PhraseContext retains only normalized English or Hebrew words.
            // Ambiguous words can inform phrases without confirming a layout.
            if let Some(word) = phrase.previous_word() {
                history.observe_visible(word);
            } else {
                history.clear();
            }
        }
        if part.contains(['\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}']) {
            phrase.clear();
            history.clear();
        }
    }
    (phrase, history.run())
}

fn readings_for_layout(c: char, current: Language) -> Option<(char, char, bool)> {
    match current {
        Language::English => readings(c),
        // Prefer unshifted keys for letters, while allowing shifted symbols.
        Language::Hebrew => (' '..='~')
            .filter(|c| !c.is_ascii_uppercase())
            .filter_map(readings)
            .filter(|key| key.1 == c)
            .min_by_key(|key| key.2),
    }
}

fn readings(c: char) -> Option<(char, char, bool)> {
    #[cfg(target_os = "linux")]
    let (hebrew, shift) = {
        let (key, shift) = crate::keymap::english_char_to_evkey_shifted(c)?;
        (crate::keymap::evkey_to_hebrew_char(key)?, shift)
    };
    #[cfg(not(target_os = "linux"))]
    let (hebrew, shift) = {
        let (key, shift) = crate::keymap::english_char_to_key(c)?;
        (crate::keymap::key_to_hebrew_char(key)?, shift)
    };
    let hebrew = crate::keymap::hebrew_char_shifted(Some(c), Some(hebrew), shift)?;
    Some((c.to_ascii_lowercase(), hebrew, shift))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_preview_discards_an_old_request_and_keeps_the_current_result() {
        use std::sync::{mpsc, Arc};
        let config = Arc::new(crate::config::Config::default());
        let mut live = LivePreview::default();
        let (old_tx, old_rx) = mpsc::channel();
        live.request = Some((0, false, Arc::clone(&config)));
        live.pending = Some(old_rx);
        let (wake, ready) = mpsc::channel();
        let next = EXAMPLES
            .iter()
            .position(|example| example.word() == "akuo")
            .unwrap();
        live.update(next, false, &config, move || {
            let _ = wake.send(());
        });
        assert!(old_tx.send("old preview".into()).is_err());
        ready
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        live.update(next, false, &config, || panic!("unexpected refresh"));
        assert!(live.pending.is_none());
        assert!(live.text.contains("akuo"), "{}", live.text);
    }

    #[test]
    fn declaration_and_prose_distinguish_the_same_physical_input() {
        for word in ["akuo", "recieve", "keyboad"] {
            let (text, reason, _) = preview(word, Language::English, Some("let mut")).unwrap();
            assert_eq!(text, word);
            assert_eq!(reason, "Possible declaration");
        }
        assert_eq!(
            preview("recieve", Language::English, Some("I didn't"))
                .unwrap()
                .0,
            "receive"
        );
        assert_eq!(
            preview("akuo", Language::English, Some("let\n")).unwrap().0,
            "שלום"
        );
    }

    #[test]
    fn conversation_resolves_close_spellings_only_in_matching_context() {
        for (layout, context, typo, expected) in [
            (Language::English, "please send me the", "lnik", "link"),
            (Language::English, "sent me the latest", "lnik", "link"),
            (Language::English, "sending you a direct", "lnik", "link"),
            (Language::Hebrew, "שלחתי לך", "קישיר", "קישור"),
            (Language::Hebrew, "קבענו", "פוישה", "פגישה"),
            (Language::English, "check your", "mial", "mail"),
            (Language::English, "she checked her", "mial", "mail"),
            (Language::English, "he checked his", "mial", "mail"),
            (Language::English, "sent her the", "lnik", "link"),
            (Language::English, "credit", "caed", "card"),
            (Language::Hebrew, "שלח לי", "קישיר", "קישור"),
            (Language::Hebrew, "תחנת", "רבכת", "רכבת"),
            (Language::Hebrew, "תודה על", "הזערה", "העזרה"),
        ] {
            assert_eq!(preview(typo, layout, None).unwrap().0, typo);
            assert_eq!(
                preview(typo, layout, Some(context)).unwrap().0,
                expected,
                "{context} {typo}"
            );
        }
        for (context, word) in [
            ("send. me the", "lnik"),
            ("send לי", "lnik"),
            ("send me a different", "lnik"),
            ("credit the", "caed"),
            ("send me the", "LNIK"),
            ("send me the", "line"),
        ] {
            assert_eq!(
                preview(word, Language::English, Some(context)).unwrap().0,
                word
            );
        }
    }

    #[test]
    fn phrase_evidence_can_overrule_a_cheaper_edit_or_stop_a_bad_guess() {
        for (layout, context, typed, expected) in [
            (Language::English, "we booked a", "fliht", "flight"),
            (Language::English, "we booked a", "tickt", "ticket"),
            (Language::English, "we booked a", "flint", "flint"),
            (Language::English, "we booked a", "tick", "tick"),
            (Language::Hebrew, "שלחתי לך", "קשיור", "קשיור"),
        ] {
            assert_eq!(
                preview(typed, layout, Some(context)).unwrap().0,
                expected,
                "{context} {typed}"
            );
        }
        let isolated = preview("fliht", Language::English, None).unwrap().0;
        assert_ne!(isolated, "flight");
        assert_eq!(
            preview("fliht", Language::English, Some("we booked a."))
                .unwrap()
                .0,
            isolated
        );
    }

    #[test]
    fn same_typo_can_mean_different_things_in_different_requests() {
        for (context, expected) in [
            ("send me the", "files"),
            ("upload both", "files"),
            ("fill in this", "field"),
            ("we walked across the soccer", "field"),
            ("send a", "fiels"),
            ("send me the wrong", "fiels"),
        ] {
            assert_eq!(
                preview("fiels", Language::English, Some(context))
                    .unwrap()
                    .0,
                expected,
                "{context}"
            );
        }
    }

    #[test]
    fn earlier_word_breaks_a_tie_without_crossing_a_boundary() {
        for (context, expected) in [
            (
                "they saw whoever and i said however then they saw",
                "whoever",
            ),
            ("they saw whoever and i said however then i said", "however"),
            (
                "they saw whoever and they saw however then they saw",
                "hwoever",
            ),
            ("however and another", "however"),
            ("whoever and another", "whoever"),
            ("whoever. and another", "hwoever"),
            ("whoever שלום and another", "hwoever"),
            ("whoever\nand another", "hwoever"),
        ] {
            assert_eq!(
                preview("hwoever", Language::English, Some(context))
                    .unwrap()
                    .0,
                expected,
                "{context}"
            );
        }
    }

    #[test]
    fn preview_rejects_inputs_outside_one_tracked_word() {
        for word in ["", "hello world", "🙂"] {
            assert!(preview(word, Language::English, None).is_err());
        }
        assert!(preview(
            &"a".repeat(crate::types::MAX_WORD_KEYS + 1),
            Language::English,
            None
        )
        .is_err());
    }

    #[test]
    fn shifted_hebrew_preview_symbols_keep_their_actual_readings() {
        for c in "~!@#$%^&*()_+{}|:\"<>?".chars() {
            let key = readings_for_layout(c, Language::Hebrew).unwrap();
            assert_eq!(key.1, c);
            assert!(key.2, "{c:?}");
        }
        let symbols = if cfg!(target_os = "macos") {
            "׳ֿ"
        } else {
            "'\\"
        };
        for c in "שלום0123456789[]/.,;".chars().chain(symbols.chars()) {
            let key = readings_for_layout(c, Language::Hebrew).unwrap();
            assert_eq!(key.1, c);
            assert!(!key.2, "{c:?}");
        }
        assert_eq!(
            readings_for_layout('(', Language::Hebrew),
            Some((')', '(', true))
        );
        assert_eq!(
            readings_for_layout('A', Language::English),
            Some(('a', 'ש', true))
        );
        assert!(readings_for_layout('🙂', Language::Hebrew).is_none());
    }

    #[test]
    fn preview_keeps_mixed_case_on_reviewed_typos() {
        for (word, expected) in [("tEh", "tEh"), ("teh", "the")] {
            assert_eq!(preview(word, Language::English, None).unwrap().0, expected);
        }
    }

    #[test]
    fn short_alternate_readings_do_not_erase_capitalized_prefixes() {
        for (word, expected) in [
            ("Regev", "Regev"),
            ("Regev!", "Regev!"),
            ("regev", "קה"),
            ("Reportt", "Report"),
            ("Recieve!", "Receive!"),
            ("Updtae", "Update"),
            ("Welcom", "Welcome"),
            ("Datxa", "Data"),
            ("Plaqn", "Plan"),
            ("Rouxte", "Route"),
            ("Pagre", "Page"),
            ("Fieald", "Field"),
            ("Crexate", "Create"),
            ("Theakuo", "שלום"),
            ("Keyakuo", "שלום"),
            ("helloakuo", "שלום"),
        ] {
            assert_eq!(preview(word, Language::English, None).unwrap().0, expected);
        }
    }

    #[test]
    fn rejected_merged_name_never_calls_the_layout_switcher() {
        for (word, expected) in [("Yehudit", false), ("Theakuo", true)] {
            let keys: Vec<_> = word.chars().map(|c| readings(c).unwrap()).collect();
            let switched = std::cell::Cell::new(0);
            let result = dictionary::check_and_correct_in_context(
                &keys,
                |k| Some(k.0),
                |k| Some(k.1),
                |k| k.2,
                Run::default(),
                dictionary::en_dict(),
                dictionary::he_dict(),
                Some(Language::English),
                false,
                None,
                |_| {
                    switched.set(switched.get() + 1);
                    crate::layout::LayoutSwitch::Switched
                },
            );
            assert_eq!(result.fix.is_some(), expected);
            assert_eq!(switched.get(), usize::from(expected));
        }
    }

    #[test]
    fn merged_token_preview_protects_case_in_the_prefix() {
        for (word, expected) in [
            ("heLlorecieve", "heLlorecieve"),
            ("HELLOrecieve", "HELLOrecieve"),
            ("helloRecieve!", "Receive!"),
        ] {
            assert_eq!(preview(word, Language::English, None).unwrap().0, expected);
        }
    }

    #[test]
    fn shifted_punctuation_preview_preserves_corrections_and_wrappers() {
        for (word, current, expected) in [
            ("akuo!", Language::English, "שלום!"),
            ("שלום!", Language::Hebrew, "שלום!"),
            ("תודדה?", Language::Hebrew, "תודה?"),
            ("(תודדה!)", Language::Hebrew, "(תודה!)"),
            ("{רקבןקהק?}", Language::Hebrew, "{receive?}"),
        ] {
            let (after, _, details) = preview(word, current, None).unwrap();
            assert_eq!(after, expected, "{word:?}; {details}");
        }
    }
}
