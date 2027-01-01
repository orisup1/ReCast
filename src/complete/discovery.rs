//! Suggest additions from an explicit sample. No access to captured keystrokes,
//! learning tables, or files. Only the reviewed list goes through RuleEditor.

use super::phrases::PHRASES;
use crate::platform::engine::MAX_SELECTION_BYTES;
use crate::types::MAX_WORD_KEYS;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

const MAX_WORDS: usize = 12;
const MAX_RESULTS: usize = 20;

struct Candidate {
    display: String,
    words: usize,
    chars: usize,
    starts: Vec<usize>,
}

/// Each window contains a single script and stops at punctuation, code,
/// line breaks or a token that isn't a plain word. Use positions rather
/// than text comparisons to avoid suppressing unrelated occurrences.
fn windows(text: &str, mut visit: impl FnMut(usize, &[&str])) -> usize {
    let mut window = Vec::with_capacity(MAX_WORDS);
    let mut end = 0;
    let mut position = 0;
    crate::dictionary::rescue::prose_tokens(text, |token, start| {
        if token.is_empty() {
            return;
        }
        if !text[end..start]
            .chars()
            .all(|c| matches!(c, ' ' | '\t' | '\u{a0}'))
        {
            window.clear();
        }
        end = start + token.len();
        let left = token.trim_start_matches(['(', '[', '"', '“', '«']);
        if left != token {
            window.clear();
        }
        let word =
            left.trim_end_matches(['.', ',', '!', '?', ';', ':', ')', ']', '"', '”', '»', '…']);
        if word.is_empty()
            || word.len() > MAX_WORD_KEYS * 2
            || !(word.bytes().all(|b| b.is_ascii_alphabetic())
                || word.chars().all(|c| ('א'..='ת').contains(&c)))
        {
            window.clear();
            return;
        }
        if window
            .last()
            .is_some_and(|w: &&str| w.is_ascii() != word.is_ascii())
        {
            window.clear();
        }
        if window.len() == MAX_WORDS {
            window.remove(0);
        }
        window.push(word);
        position += 1;
        for len in 2..=window.len() {
            visit(position - len, &window[window.len() - len..]);
        }
        if left != word {
            window.clear();
        }
    });
    position
}

/// Output doubles as a pasteable phrase list. Count comments are stripped
/// when the editor merges the review into the pending draft.
pub(crate) fn find(sample: &str, draft: &str) -> Result<String, String> {
    if sample.len() > MAX_SELECTION_BYTES || sample.contains('\0') {
        return Err("Use up to 64 KiB of text without NUL characters.".into());
    }
    let known: HashSet<_> = draft
        .lines()
        .chain(PHRASES.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_ascii_lowercase)
        .collect();
    let mut groups = HashMap::new();
    let size = windows(sample.trim_start_matches('\u{feff}'), |start, words| {
        if words[0].chars().count() < 2
            || words.iter().all(|word| word.eq_ignore_ascii_case(words[0]))
        {
            return;
        }
        let chars = words.iter().map(|w| w.chars().count()).sum::<usize>() + words.len() - 1;
        if !(7..=MAX_WORD_KEYS).contains(&chars) {
            return;
        }
        let display = words.join(" ");
        let group = groups
            .entry(display.to_ascii_lowercase())
            .or_insert_with(|| Candidate {
                display,
                words: words.len(),
                chars,
                starts: Vec::new(),
            });
        // Repetition must include two independent occurrences.
        if group
            .starts
            .last()
            .is_none_or(|&pos| start >= pos + words.len())
        {
            group.starts.push(start);
        }
    });
    let mut ranked: Vec<_> = groups
        .into_iter()
        .filter(|(_, group)| group.starts.len() >= 2)
        .collect();
    // Approximate saved typing after a three-letter prefix. Prefer the
    // longer phrase on ties and use source order as a deterministic fallback.
    ranked.sort_unstable_by_key(|(_, group)| {
        (
            std::cmp::Reverse((group.chars - 3) * group.starts.len()),
            std::cmp::Reverse(group.chars),
            group.starts[0],
        )
    });
    let mut covered = vec![false; size];
    let mut report = String::new();
    let mut shown = 0;
    for (key, group) in ranked {
        // A repeated two-word unit can otherwise outrank itself as a
        // four-word phrase ("project update project update").
        let words: Vec<_> = key.split(' ').collect();
        if (2..=words.len() / 2).any(|period| words[period..] == words[..words.len() - period]) {
            continue;
        }
        let spans = || group.starts.iter().map(|&pos| pos..pos + group.words);
        if spans()
            .filter(|span| !covered[span.clone()].contains(&true))
            .take(2)
            .count()
            < 2
        {
            continue;
        }
        // Known phrases also absorb their fragments.
        for span in spans() {
            covered[span].fill(true);
        }
        if !known.contains(&key) {
            write!(report, "# {} occurrences", group.starts.len()).unwrap();
            if let Some(key) = super::phrases::initials(&group.display) {
                write!(report, " · initials {key}").unwrap();
            }
            writeln!(report, "\n{}", group.display).unwrap();
            shown += 1;
            if shown == MAX_RESULTS {
                break;
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::complete::{phrases, RuleEditor, RuleKind, RulePage};

    #[test]
    fn ranks_independent_repeats_normalizes_spacing_and_suppresses_fragments() {
        let text = "Weekly  Project Update.\nweekly project update!\nWEEKLY\tPROJECT UPDATE\nסיכום ישיבה. סיכום ישיבה!";
        let report = find(text, "").unwrap();
        assert_eq!(
            report,
            "# 3 occurrences · initials wpu\nWeekly Project Update\n# 2 occurrences\nסיכום ישיבה\n"
        );
        assert_eq!(phrases::personal_entries(&report).unwrap().len(), 2);
        assert_eq!(
            find(text, "weekly project update").unwrap(),
            "# 2 occurrences\nסיכום ישיבה\n"
        );
        assert!(find("good morning. Good morning!", "").unwrap().is_empty());
    }

    #[test]
    fn preserves_repeated_sentences_and_collapses_periodic_phrases() {
        let line = "Please send me the monthly project update before Friday";
        let report = find(&format!("{line}. {line}."), "").unwrap();
        assert_eq!(report.lines().nth(1), Some(line));
        assert_eq!(report.lines().count(), 2);
        let repeated = "project update ".repeat(6);
        assert_eq!(
            find(&repeated, "").unwrap(),
            "# 6 occurrences\nproject update\n"
        );
    }

    #[test]
    fn never_joins_across_non_prose_or_counts_code() {
        for split in [
            "\n",
            ". ",
            ", ",
            " test@example.com ",
            " https://example.org ",
            " \u{202e} ",
            " foo_bar ",
            " שלום ",
            " `inline code` ",
            " 42 ",
        ] {
            let sample = format!("secret{split}project. secret{split}project.");
            assert_eq!(find(&sample, "").unwrap(), "", "{split:?}");
        }
        assert!(find(
            "~~~md\nsecret project\nsecret project\n~~~\n`another secret`\n`another secret`",
            ""
        )
        .unwrap()
        .is_empty());
        assert!(find("alpha beta alpha", "").unwrap().is_empty());
        assert!(find("alpha beta\0alpha beta", "").is_err());
        assert!(find(&"a".repeat(MAX_SELECTION_BYTES + 1), "").is_err());
    }

    #[test]
    fn deterministic_limit_and_valid_output() {
        let mut sample = String::new();
        for c in 'a'..='z' {
            writeln!(sample, "team project{c}. Team project{c}.").unwrap();
        }
        let report = find(&sample, "").unwrap();
        assert_eq!(report, find(&sample, "").unwrap());
        let entries = phrases::personal_entries(&report).unwrap();
        assert_eq!(entries.len(), MAX_RESULTS);
        assert_eq!(entries[0], "team projecta");
    }

    #[test]
    fn discovery_keeps_unsaved_edits_and_never_saves_the_sample() {
        let draft = "# custom\r\nweekly project update";
        let mut editor = RuleEditor {
            page: RulePage::List,
            kind: RuleKind::Phrases,
            text: draft.into(),
            original: None,
        };
        assert!(!editor.act(2).unwrap());
        assert!(editor.text.is_empty());
        editor.text = "weekly project update. weekly project update.".into();
        assert!(editor.act(0).is_err());
        assert!(editor.save().is_err());
        assert!(!editor.act(1).unwrap());
        assert_eq!(editor.text, draft);

        for cancel in [true, false] {
            assert!(!editor.act(2).unwrap());
            editor.text =
                "release planning meeting. Release planning meeting. private singleton.".into();
            assert!(!editor.act(0).unwrap());
            assert!(!editor.text.contains("private"));
            assert!(editor.save().is_err());
            if cancel {
                assert!(!editor.act(1).unwrap());
                assert_eq!(editor.text, draft);
                continue;
            }
            editor.text.push_str("invalid");
            assert!(editor.act(0).is_err());
            editor.text = "weekly project update".into();
            assert!(editor.act(0).is_err());
            editor.text = "# 2 occurrences\nrelease planning meeting".into();
            assert!(!editor.act(0).unwrap());
            assert_eq!(editor.text, format!("{draft}\r\nrelease planning meeting"));
            assert_eq!(editor.original, None);
        }
    }
}
