//! Explicit phrase completion. Index the words from which a phrase can still
//! be finished. Earlier words are evidence only, never part of the edit.

use crate::config::Config;
use crate::dictionary::{trim_sentence_punctuation, without_word_frame};
use crate::types::Language;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub(super) const PHRASES: &str = include_str!("phrases.txt");

struct Continuation {
    preceding: String,
    text: String,
}

pub(super) struct Index {
    entries: HashMap<String, Vec<Continuation>>,
    personal: Vec<String>,
    initials: HashMap<String, Vec<usize>>,
}

pub(crate) fn personal_count() -> usize {
    crate::types::lock_forgiving(live()).personal.len()
}

// A query holds its snapshot through ranking, even if the editor saves.
pub(super) fn live() -> &'static Mutex<Arc<Index>> {
    static INDEX: OnceLock<Mutex<Arc<Index>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let initial =
            parse(&super::read_user_file("phrases.txt")).unwrap_or_else(|_| parse("").unwrap());
        Mutex::new(initial)
    })
}

pub(super) fn personal_entries(text: &str) -> Result<Vec<&str>, String> {
    let mut personal = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let error = |reason: &str| format!("Line {}: {reason}", i + 1);
        if line.chars().count() > crate::types::MAX_WORD_KEYS {
            return Err(error("Use at most 64 characters per phrase"));
        }
        if !line.contains(' ')
            || line.contains("  ")
            || !(line.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
                || line.chars().all(|c| ('א'..='ת').contains(&c) || c == ' '))
        {
            return Err(error(
                "Enter two or more English or Hebrew words separated by single spaces",
            ));
        }
        if !seen.insert(line.to_ascii_lowercase()) {
            return Err(error("Duplicate phrase"));
        }
        if personal.len() >= 1024 {
            return Err(error("Use at most 1024 phrases"));
        }
        personal.push(line);
    }

    Ok(personal)
}

pub(super) fn initials(phrase: &str) -> Option<String> {
    let key: String = phrase
        .split(' ')
        .filter_map(|word| word.chars().next())
        .map(|letter| letter.to_ascii_lowercase())
        .collect();
    (key.chars().count() >= 3).then_some(key)
}

pub(super) fn parse(text: &str) -> Result<Arc<Index>, String> {
    let personal = personal_entries(text)?;
    let mut by_initials = HashMap::<String, Vec<usize>>::new();
    for (i, phrase) in personal.iter().enumerate() {
        if let Some(key) = initials(phrase) {
            by_initials.entry(key).or_default().push(i);
        }
    }

    let mut map = HashMap::<_, Vec<_>>::new();
    for phrase in personal.iter().copied().chain(
        PHRASES
            .lines()
            .filter(|s| !s.is_empty() && !s.starts_with('#')),
    ) {
        let mut start = 0;
        for (end, _) in phrase.match_indices(' ') {
            let word = &phrase[start..end];
            map.entry(word.to_ascii_lowercase())
                .or_default()
                .push(Continuation {
                    preceding: phrase[..start].trim_end().to_ascii_lowercase(),
                    text: phrase[start..].to_owned(),
                });
            start = end + 1;
        }
    }
    // Stable order within each level is the editorial order in phrases.txt.
    for entries in map.values_mut() {
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.preceding.len()));
    }
    Ok(Arc::new(Index {
        entries: map,
        initials: by_initials,
        personal: personal.into_iter().map(str::to_owned).collect(),
    }))
}

impl Index {
    fn matches<'a>(&'a self, word: &str, before: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.matching_entries(word, before, |_| true)
    }

    fn matching_entries<'a>(
        &'a self,
        word: &str,
        before: &'a str,
        eligible: impl Fn(&str) -> bool + 'a,
    ) -> impl Iterator<Item = &'a str> + 'a {
        let mut entries = self
            .entries
            .get(word)
            .into_iter()
            .flatten()
            .filter(move |entry| {
                if !eligible(&entry.text) {
                    return false;
                }
                let mut recent = before.split_whitespace().rev();
                entry.preceding.split_whitespace().rev().all(|word| {
                    recent
                        .next()
                        .is_some_and(|seen| seen.eq_ignore_ascii_case(word))
                })
            });
        // Prefer a specific continuation ("let me know") to unrelated phrases
        // beginning with the last word. Only equally specific matches can tie.
        let first = entries.next();
        let preceding = first.map(|entry| &entry.preceding);
        first
            .into_iter()
            .chain(entries.take_while(move |entry| Some(&entry.preceding) == preceding))
            .map(|entry| entry.text.as_str())
    }

    // Look up the last complete word, then match the typed prefix against
    // its continuations. Filter before choosing specificity so an unrelated longer context
    // cannot hide a shorter match.
    fn partials<'a>(
        &'a self,
        before: &'a str,
        prefix: &'a str,
    ) -> impl Iterator<Item = &'a str> + 'a {
        let before = before.trim_end();
        let (earlier, last) = before
            .rsplit_once(char::is_whitespace)
            .unwrap_or(("", before));
        self.matching_entries(&last.to_ascii_lowercase(), earlier, move |text| {
            text.split_once(' ').is_some_and(|(_, rest)| {
                rest.split_once(' ').is_some_and(|(word, _)| {
                    word.len() > prefix.len()
                        && word
                            .get(..prefix.len())
                            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
                })
            })
        })
        .filter_map(|text| text.split_once(' ').map(|(_, rest)| rest))
    }
}

fn core(text: &str, lang: Language) -> &str {
    trim_sentence_punctuation(without_word_frame(text, lang), lang)
}

/// Merge into the active layout only. Use literal prefixes from recent prose
/// or the leading local word, never a spelling guess or alternate reading.
pub(crate) fn add(
    offers: &mut Vec<String>,
    layouts: &mut Vec<Language>,
    visible: &str,
    lang: Language,
    before: &str,
    finished: bool,
    typeable: impl Fn(&str) -> bool,
) {
    let config = Config::global();
    if !config.complete_enabled || !config.phrase_completion {
        return;
    }
    let typed = core(visible, lang);
    let length = typed.chars().count();
    if length < config.complete_min_len || typed.is_empty() {
        return;
    }
    let prose = match lang {
        Language::English => {
            typed.bytes().all(|c| c.is_ascii_alphabetic())
                && typed.bytes().skip(1).all(|c| c.is_ascii_lowercase())
        }
        Language::Hebrew => typed.chars().all(|c| ('א'..='ת').contains(&c)),
    };
    if !prose && !(lang == Language::English && typed.bytes().all(|c| c.is_ascii_uppercase())) {
        return;
    }
    let word = typed.to_ascii_lowercase();
    let index = crate::types::lock_forgiving(live()).clone();
    let mut phrases = index
        .matches(if prose { &word } else { "" }, before)
        .peekable();
    let exact = phrases.peek().is_some();
    let mut choices = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let Some((head, tail)) = visible.split_once(typed) else {
        return;
    };
    // Initials are an explicit lookup, never an automatic expansion.
    // Preserve the stored case and surrounding punctuation. A literal
    // trigger after Space still owns the first phrase slot.
    let mut push = |body: &str| {
        let text = format!("{head}{body}{tail}");
        if seen.insert(text.to_ascii_lowercase()) && typeable(&text) {
            choices.push(text);
        }
    };
    if !(finished && exact) {
        if let Some(matches) = index.initials.get(&word) {
            for &i in matches {
                push(&index.personal[i]);
            }
        }
    }
    let mut add = |phrase: &str| {
        let Some(rest) = phrase.get(word.len()..) else {
            return;
        };
        push(&format!("{typed}{rest}"));
    };
    // "looking for" can still become "looking forward" mid-word.
    // Once Space confirms "for", keep its exact continuations first.
    if prose && (!finished || !exact) {
        index.partials(before, &word).for_each(&mut add);
    }
    phrases.for_each(&mut add);
    // A name or project may have no dictionary entry. Preserve file order
    // and require a literal prefix before offering personal starters.
    if prose && !exact && length >= 3 {
        for phrase in &index.personal {
            if phrase
                .get(..word.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&word))
            {
                add(phrase);
            }
        }
    }
    if prose && !exact && length >= 4 {
        let continuation = offers
            .first()
            .filter(|_| layouts.first() == Some(&lang))
            .map(|text| core(text, lang))
            .filter(|lead| lead.len() > typed.len() && lead.starts_with(typed))
            .and_then(|lead| index.matches(&lead.to_ascii_lowercase(), before).next());
        if let Some(phrase) = continuation {
            add(phrase);
        }
    }
    if choices.is_empty() {
        return;
    }

    // Keep a word on the first tap mid-word. After Space, a complete trigger
    // is a stronger request to continue. Reserve at least half the first page
    // for single words and keep every remaining choice reachable.
    let first = usize::from(!(finished && exact));
    let mut phrases = choices.into_iter();
    for position in [first, first + 2] {
        let Some(choice) = phrases.next() else {
            return;
        };
        let at = position.min(offers.len());
        offers.insert(at, choice);
        layouts.insert(at, lang);
    }
    let start = super::MAX_CANDIDATES.min(offers.len());
    layouts.splice(start..start, std::iter::repeat_n(lang, phrases.len()));
    offers.splice(start..start, phrases);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn personal_entries_validate_and_rank_before_bundled_ties() {
        let index = parse("# greeting\nGood Morning Team\nיום הולדת נפלא").unwrap();
        assert_eq!(index.personal.len(), 2);
        assert_eq!(index.matches("good", "").next(), Some("Good Morning Team"));
        assert_eq!(index.partials("GOOD", "mo").next(), Some("Morning Team"));
        assert_eq!(index.matches("הולדת", "יום").next(), Some("הולדת נפלא"));
        for bad in [
            "one",
            "one  two",
            "one שלום",
            "one two!",
            "one two\nOne Two",
            "one \u{202e}two",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_entry_is_unique_typeable_and_reachable_from_its_first_word() {
        let index = parse("").unwrap();
        let mut seen = HashSet::new();
        for text in PHRASES
            .lines()
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            assert!(seen.insert(text), "{text}");
            assert!(
                text.chars().count() <= crate::types::MAX_WORD_KEYS,
                "{text}"
            );
            let first = text.split_once(' ').unwrap().0;
            assert!(first.chars().count() >= crate::config::DEFAULT_COMPLETE_MIN_LEN);
            assert!(text.split(' ').all(|word| !word.is_empty()));
            if text.is_ascii() {
                assert!(text.bytes().all(|b| b.is_ascii_alphabetic() || b == b' '));
            } else {
                assert!(text.chars().all(|c| ('א'..='ת').contains(&c) || c == ' '));
                assert!(crate::keymap::hebrew_text_to_physical_english(text).is_some());
            }
            assert!(
                index.matches(first, "").any(|offer| offer == text),
                "{text}"
            );
        }
    }

    #[test]
    fn history_prefers_the_longest_contiguous_match_and_stops_at_boundaries() {
        for (before, word, offer) in [
            ("please let", "me", "me know"),
            ("thank you", "for", "for your help"),
            ("looking forward to", "hearing", "hearing from you"),
            ("יום", "הולדת", "הולדת שמח"),
            ("סוף", "שבוע", "שבוע נעים"),
        ] {
            assert_eq!(parse("").unwrap().matches(word, before).next(), Some(offer));
            assert!(!parse("").unwrap().matches(word, "").any(|s| s == offer));
            assert!(!parse("")
                .unwrap()
                .matches(word, &format!("{before} other"))
                .any(|s| s == offer));
        }
    }

    #[test]
    fn phrase_insertion_preserves_word_order_and_the_visible_frame() {
        for (text, phrase, lang) in [
            ("('Good!'),", "('Good morning!'),", Language::English),
            ("[תודה]!", "[תודה רבה]!", Language::Hebrew),
        ] {
            for finished in [true, false] {
                let original = ["one", "two", "three", "four", "five"].map(str::to_owned);
                let mut offers = original.to_vec();
                let mut layouts = vec![lang.other(); original.len()];
                add(&mut offers, &mut layouts, text, lang, "", finished, |_| {
                    true
                });
                assert_eq!(layouts.len(), offers.len());
                for (choice, &layout) in offers.iter().zip(&layouts) {
                    assert_eq!(layout == lang, choice.contains(' '));
                }
                assert_eq!(offers[usize::from(!finished)], phrase);
                assert_eq!(offers.iter().collect::<HashSet<_>>().len(), offers.len());
                assert_eq!(offers[..4].iter().filter(|s| s.contains(' ')).count(), 2);
                offers.retain(|s| !s.contains(' '));
                assert_eq!(offers, original);
            }
        }
    }

    #[test]
    fn partial_phrases_use_contiguous_context_without_replacing_prior_words() {
        for (lang, before, typed, expected) in [
            (Language::English, "I am LOOKING ", "Fo,", "Forward to it,"),
            (Language::English, "thank you", "fo", "for your help"),
            (Language::Hebrew, "יום", "הו", "הולדת שמח"),
        ] {
            for finished in [false, true] {
                let mut offers = vec!["unrelated".to_owned()];
                let mut layouts = vec![lang.other()];
                add(
                    &mut offers,
                    &mut layouts,
                    typed,
                    lang,
                    before,
                    finished,
                    |_| true,
                );
                assert_eq!(offers[0], "unrelated");
                assert_eq!(offers[1], expected);
                assert_eq!(layouts[1], lang);
                assert_eq!(layouts.len(), offers.len());
            }
        }
        for before in ["", "looking.", "looking elsewhere"] {
            assert_eq!(parse("").unwrap().partials(before, "fo").next(), None);
        }
    }

    #[test]
    fn only_literal_prose_can_introduce_phrases() {
        for prefix in [
            "gOOd",
            "GOOD",
            "good2",
            "good_day",
            "good.exe",
            "#good",
            "goodשלום",
            "go",
            "godo",
        ] {
            let mut offers = vec!["good".to_owned()];
            add(
                &mut offers,
                &mut vec![Language::English],
                prefix,
                Language::English,
                "",
                true,
                |_| true,
            );
            assert_eq!(offers, ["good"], "{prefix}");
        }
        let mut offers = vec!["keyboard".to_owned(), "keyboardist".to_owned()];
        add(
            &mut offers,
            &mut vec![Language::English; 2],
            "keyb",
            Language::English,
            "",
            false,
            |_| true,
        );
        assert_eq!(offers, ["keyboard", "keyboard layout", "keyboardist"]);
        let mut offers = Vec::new();
        add(
            &mut offers,
            &mut Vec::new(),
            "תודה",
            Language::Hebrew,
            "",
            true,
            |_| false,
        );
        assert!(offers.is_empty());
    }
}
