//! Explicit phrase completion. Index the words from which a phrase can still
//! be finished. Earlier words are evidence only, never part of the edit.

use crate::config::Config;
use crate::dictionary::{trim_sentence_punctuation, without_word_frame};
use crate::types::Language;
use std::collections::HashMap;
use std::sync::OnceLock;

const PHRASES: &str = include_str!("phrases.txt");

struct Continuation {
    preceding: &'static str,
    text: &'static str,
}

fn index() -> &'static HashMap<&'static str, Vec<Continuation>> {
    static INDEX: OnceLock<HashMap<&str, Vec<Continuation>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::<_, Vec<_>>::new();
        for phrase in PHRASES
            .lines()
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let mut start = 0;
            for (end, _) in phrase.match_indices(' ') {
                let word = &phrase[start..end];
                map.entry(word).or_default().push(Continuation {
                    preceding: phrase[..start].trim_end(),
                    text: &phrase[start..],
                });
                start = end + 1;
            }
        }
        // Stable order within each level is the editorial order in phrases.txt.
        for entries in map.values_mut() {
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.preceding.len()));
        }
        map
    })
}

fn matches<'a>(word: &str, before: &'a str) -> impl Iterator<Item = &'static str> + 'a {
    let mut entries = index()
        .get(word)
        .into_iter()
        .flatten()
        .filter(move |entry| {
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
    let preceding = first.map(|entry| entry.preceding);
    first
        .into_iter()
        .chain(entries.take_while(move |entry| Some(entry.preceding) == preceding))
        .map(|entry| entry.text)
}

fn core(text: &str, lang: Language) -> &str {
    trim_sentence_punctuation(without_word_frame(text, lang), lang)
}

/// Merge into the active layout only. A partial prefix can extend the leading
/// literal word offer, never a spelling guess or an alternate keyboard reading.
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
    if !prose {
        return;
    }
    let word = typed.to_ascii_lowercase();
    let mut phrases = matches(&word, before).peekable();
    let exact = phrases.peek().is_some();
    let mut choices = Vec::new();
    let Some((head, tail)) = visible.split_once(typed) else {
        return;
    };
    let mut add = |phrase: &str| {
        let Some(rest) = phrase.strip_prefix(&word) else {
            return;
        };
        let text = format!("{head}{typed}{rest}{tail}");
        if typeable(&text) && !choices.contains(&text) {
            choices.push(text);
        }
    };
    if exact {
        phrases.for_each(&mut add);
    } else if length >= 4 {
        let continuation = offers
            .first()
            .filter(|_| layouts.first() == Some(&lang))
            .map(|text| core(text, lang))
            .filter(|lead| lead.len() > typed.len() && lead.starts_with(typed))
            .and_then(|lead| matches(&lead.to_ascii_lowercase(), before).next());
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
    fn every_entry_is_unique_typeable_and_reachable_from_its_first_word() {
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
            assert!(matches(first, "").any(|offer| offer == text), "{text}");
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
            assert_eq!(matches(word, before).next(), Some(offer));
            assert!(!matches(word, "").any(|s| s == offer));
            assert!(!matches(word, &format!("{before} other")).any(|s| s == offer));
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
