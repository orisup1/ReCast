//! Layout-only rescue for mixed selections. Each word needs evidence in its
//! own right. Never infer a layout for the rest of a document from one word.

use super::{
    en_dict, en_freq, english_form_rank, he_dict, he_freq, ranked_hebrew_stem, valid_loose,
    FREQ_COMMON_MAX, INFERRED_STEM_MAX_RANK, SHORT_MAX,
};
use crate::types::{Language, MAX_WORD_KEYS};
use std::ops::Range;

pub(crate) struct Edit {
    pub(crate) range: Range<usize>,
    pub(crate) replacement: String,
    target: Language,
    strong: bool,
}

/// Work in original byte offsets. Joining only the edited spans preserves
/// CRLF, bidi marks, spacing and punctuation without reconstructing them.
pub(crate) fn convert(text: &str) -> String {
    render(text, |_, _| true)
}

/// Report only accepted edits, from the same pass that builds the result.
pub(crate) fn preview(text: &str) -> (usize, String) {
    let mut report = format!("{HEADER}\n");
    let result = review(text, |row| {
        report.push_str(row);
        report.push('\n');
        true
    });
    (result.len(), report)
}

const HEADER: &str = "line\tcolumn\tstart_byte\tend_byte\tfrom\tto\tevidence";

/// Treat the file as a filter only. Never take offsets or replacement text
/// from it. An ordered subset lets us validate in one pass.
pub(crate) fn apply_review(text: &str, report: &str) -> Result<String, String> {
    let mut rows = report.trim_start_matches('\u{feff}').lines();
    if rows.next() != Some(HEADER) {
        return Err("Expected the original --rescue-preview header.".into());
    }
    let mut pending = rows.enumerate().peekable();
    let result = review(text, |row| {
        pending.next_if(|(_, saved)| *saved == row).is_some()
    });
    if let Some((index, _)) = pending.next() {
        return Err(format!("Review line {} no longer matches the suggestions in order. Run --rescue-preview again.", index + 2));
    }
    Ok(result)
}

fn review(text: &str, mut accept: impl FnMut(&str) -> bool) -> String {
    let (mut line, mut column) = (1, 1);
    render(text, |skipped, edit| {
        for c in skipped.chars() {
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        let original = &text[edit.range.clone()];
        let evidence = if edit.strong { "word" } else { "neighbor" };
        let row = format!(
            "{line}\t{column}\t{}\t{}\t{original}\t{}\t{evidence}",
            edit.range.start, edit.range.end, edit.replacement
        );
        column += original.chars().count();
        accept(&row)
    })
}

/// Preserve source offsets so callers can treat omitted code as a boundary.
pub(crate) fn prose_tokens<'a>(text: &'a str, mut visit: impl FnMut(&'a str, usize)) {
    let mut offset = 0;
    let mut code_ticks = 0;
    let mut fence = None;
    for line in text.split_inclusive('\n') {
        let inside_fence = fence.is_some();
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next();
        if let Some(ch @ ('~' | '`')) = marker {
            let rest = trimmed.trim_start_matches(ch);
            let width = trimmed.len() - rest.len();
            if let Some((delimiter, minimum)) = fence {
                if ch == delimiter && width >= minimum && rest.trim().is_empty() {
                    fence = None;
                }
            } else if code_ticks == 0 && width >= 3 && (ch == '~' || !rest.contains('`')) {
                fence = Some((ch, width));
            }
        }
        if inside_fence || fence.is_some() {
            offset += line.len();
            continue;
        }
        for part in line.split_inclusive(char::is_whitespace) {
            let token = part.trim_end();
            let start = offset;
            offset += part.len();
            if token.contains('`') {
                // Skip inline code, including the delimiter tokens.
                // A shorter run inside a fence does not close it.
                for ticks in token.split(|c| c != '`').filter(|s| !s.is_empty()) {
                    if code_ticks == 0 {
                        code_ticks = ticks.len();
                    } else if code_ticks == ticks.len() {
                        code_ticks = 0;
                    }
                }
            } else if code_ticks == 0 {
                visit(token, start);
            }
        }
    }
}

pub(crate) fn layout_edits(text: &str) -> Vec<Edit> {
    let mut edits = Vec::new();
    prose_tokens(text, |token, start| {
        if let Some(edit) = candidate(token, start) {
            edits.push(edit);
        }
    });

    // A short correction needs an independently strong neighbor. Decide
    // before filtering so rejected edits never connect distant words.
    let mut keep = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        keep.push(
            edit.strong
                || index
                    .checked_sub(1)
                    .is_some_and(|i| edits[i].strong && adjacent(text, &edits[i], edit))
                || edits
                    .get(index + 1)
                    .is_some_and(|next| next.strong && adjacent(text, edit, next)),
        );
    }
    let mut keep = keep.into_iter();
    edits.retain(|_| keep.next().unwrap());
    edits
}

fn render(text: &str, mut record: impl FnMut(&str, &Edit) -> bool) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for edit in &layout_edits(text) {
        let skipped = &text[cursor..edit.range.start];
        output.push_str(skipped);
        if record(skipped, edit) {
            output.push_str(&edit.replacement);
        } else {
            output.push_str(&text[edit.range.clone()]);
        }
        cursor = edit.range.end;
    }
    output.push_str(&text[cursor..]);
    output
}

fn adjacent(text: &str, left: &Edit, right: &Edit) -> bool {
    left.target == right.target
        && text[left.range.end..right.range.start]
            .chars()
            .all(|c| matches!(c, ' ' | '\t' | '\u{a0}'))
}

pub(crate) fn protected(word: &str) -> bool {
    crate::complete::ignored(word)
        || crate::complete::learned(word)
        || crate::complete::suppressed(word)
}

fn candidate(token: &str, offset: usize) -> Option<Edit> {
    if token.len() < 2 || token.chars().count() > MAX_WORD_KEYS {
        return None;
    }
    let open = token.trim_start_matches(['(', '[', '{', '"', '“', '‘', '«']);
    let mut start = offset + (token.len() - open.len());
    let mut body = open.trim_end_matches([
        ')', ']', '}', '"', '”', '’', '»', '!', '?', ':', '…', ',', '.', ';',
    ]);
    // On Windows and Linux a word like "window" has an apostrophe at
    // both ends. Keep the W keys only for a ranked whole-word reading.
    if let Some(quoted) = body.strip_prefix('\'').and_then(|w| w.strip_suffix('\'')) {
        if valid_loose(quoted, Language::Hebrew, en_dict(), he_dict()) {
            return None;
        }
        if !quoted.contains(|c| ('א'..='ת').contains(&c))
            || ranked_reading(body, Language::English, false).is_none()
        {
            body = quoted.trim_end_matches([',', '.', ';', '!', '?', ':']);
            start += 1;
        }
    }
    let unwrapped = &token[start - offset..];
    let tail = &unwrapped[body.len()..];
    let source = match body.chars().find(|c| c.is_alphabetic())? {
        'a'..='z' => Language::English,
        'א'..='ת' => Language::Hebrew,
        _ => return None,
    };
    // Preserve mixed scripts, capitals, numbers, links, paths and identifiers.
    // Comma types tav in Hebrew, and the geresh key can represent English W.
    if !body.chars().all(|c| match source {
        Language::English => c.is_ascii_lowercase() || c == ',',
        Language::Hebrew => matches!(c, 'א'..='ת' | '׳' | '\'' | ','),
    }) {
        return None;
    }
    if valid_loose(body, source, en_dict(), he_dict())
        || super::freq_rank(body, source, en_freq(), he_freq()).is_some()
    {
        return None;
    }
    let target = source.other();
    // Comma, period and semicolon type ת, ץ and ף. Prefer a ranked,
    // literal whole word over a truncated one (אוהבת vs אוהב followed by
    // a comma). Never consume punctuation on an inferred prefix match.
    let extended = source == Language::English
        && tail
            .chars()
            .next()
            .is_some_and(|c| matches!(c, ',' | '.' | ';') && !tail[1..].starts_with(c));
    let (original, replacement) = extended
        .then(|| &unwrapped[..body.len() + 1])
        .and_then(|word| ranked_reading(word, target, false).map(|mapped| (word, mapped)))
        .or_else(|| ranked_reading(body, target, true).map(|mapped| (body, mapped)))?;
    if protected(body)
        || (original != body && protected(original))
        || (token != original && protected(token))
        || crate::complete::has_abbreviation(unwrapped, body.len())
        || (token != unwrapped
            && crate::complete::has_abbreviation(token, start - offset + body.len()))
    {
        return None;
    }
    Some(Edit {
        range: start..start + original.len(),
        strong: replacement.chars().count() > SHORT_MAX,
        replacement,
        target,
    })
}

fn ranked_reading(word: &str, target: Language, allow_prefix: bool) -> Option<String> {
    // A passage may have been typed on another platform. Both geresh
    // and ASCII apostrophe represent W in Hebrew-layout text.
    let mapped = if target == Language::English && word.contains(['׳', '\'']) {
        let w = if cfg!(target_os = "macos") { "׳" } else { "'" };
        crate::keymap::convert_selection(&word.replace(['׳', '\''], w))
    } else {
        crate::keymap::convert_selection(word)
    };
    let len = mapped.chars().count();
    if len < super::MIN_AUTOMATIC_WORD_CHARS {
        return None;
    }
    let rank = match target {
        Language::English => {
            if mapped.bytes().all(|b| b.is_ascii_lowercase()) && en_dict().contains(&mapped) {
                en_freq().rank(&mapped)?
            } else {
                english_form_rank(&mapped, en_dict(), en_freq())?
            }
        }
        Language::Hebrew => {
            if !mapped.chars().all(|c| ('א'..='ת').contains(&c)) {
                return None;
            }
            if he_dict().contains(&mapped) {
                he_freq().rank(&mapped)?
            } else if allow_prefix && len >= 5 {
                ranked_hebrew_stem(&mapped, he_dict(), he_freq(), 3)?.1
            } else {
                return None;
            }
        }
    };
    let limit = if len <= SHORT_MAX {
        FREQ_COMMON_MAX
    } else {
        INFERRED_STEM_MAX_RANK
    };
    (rank <= limit).then_some(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_directions_in_one_pass_preserve_original_framing_and_whitespace() {
        let input = "🙂  See\t(akuo guko),\r\nשלום  “יקךךם!”\u{a0}'cshev'…\n";
        let expected = "🙂  See\t(שלום עולם),\r\nשלום  “hello!”\u{a0}'בדיקה'…\n";
        assert_eq!(convert(input), expected);
        assert_eq!(convert(expected), expected);
        for target in ["world", "don't", "keyboard", "אינטרנט", "לכולם", "מקלדת"] {
            let typed = crate::keymap::convert_selection(target);
            assert_eq!(convert(&typed), target, "{typed}");
        }
    }

    #[test]
    fn punctuation_keys_can_supply_letters_without_losing_sentence_marks() {
        for (input, expected) in [
            ("[akuo], 'guko.'", "[שלום], 'עולם.'"),
            (",usv!", "תודה!"),
            ("tuvc,. gcrh, vtr.", "אוהבת. עברית הארץ"),
            ("akuo, guko...", "שלום, עולם..."),
            ("tuvc,,", "אוהב,,"),
            ("[יקךךם]?!", "[hello]?!"),
            ("'יקךךם' 'שלום'", "'hello' 'שלום'"),
            ("'ןמגם' ׳ןמגם׳", "window window"),
            ("'םרךג ׳םרךג", "world world"),
        ] {
            assert_eq!(convert(input), expected, "{input}");
        }
    }

    #[test]
    fn short_words_require_a_direct_neighbor_in_the_same_direction() {
        for (input, expected) in [
            ("tbh tuvc tu,l", "אני אוהב אותך"),
            ("tbh tbh akuo\ttbh tbh", "tbh אני שלום\tאני tbh"),
            ("tbh\nakuo, tbh", "tbh\nשלום, tbh"),
            ("tbh hello akuo", "tbh hello שלום"),
            ("tbh יקךךם", "tbh hello"),
            ("tbh tbh", "tbh tbh"),
            ("tbh\u{a0}akuo", "אני\u{a0}שלום"),
        ] {
            assert_eq!(convert(input), expected, "{input}");
        }
    }

    #[test]
    fn fenced_code_requires_a_matching_line_and_allows_longer_closers() {
        for marker in ["~~~", "```"] {
            let code = format!(
                "{marker}rust\r\nakuo {marker} guko\n{marker} extra\nakuo\n{marker}{marker}\n"
            );
            assert_eq!(convert(&format!("{code}akuo")), format!("{code}שלום"));
        }
        assert_eq!(convert("```akuo``` guko"), "```akuo``` עולם");
    }

    #[test]
    fn leave_ambiguous_and_structured_tokens_alone() {
        for unchanged in [
            "",
            "  \t\r\n",
            "r x e ש",
            "hello שלום world מקלדת",
            "neck bang אישא ביקבל",
            "AKUO Akuo aKuo akuoשלום שָׁלוֹם",
            "recieve keybaord תודדה",
            "https://akuo.example/path akuo@example.org",
            "#akuo @akuo ./akuo /akuo foo/akuo akuo.txt akuo-akuo akuo_1 akuo2",
            "akuo\u{200d} \u{202e}akuo akuo\u{2069} akuo🙂",
            "`prefix akuo guko suffix`",
            "```rust\nfoo ` akuo `\nguko\n```",
            "`unfinished akuo guko",
        ] {
            assert_eq!(convert(unchanged), unchanged);
        }
        assert_eq!(convert("`x akuo y` akuo"), "`x akuo y` שלום");
        let long = format!("{}akuo", "(".repeat(MAX_WORD_KEYS));
        assert_eq!(convert(&long), long);
    }

    #[test]
    fn common_words_survive_and_wrong_layout_edits_are_exact() {
        for (freq, lang) in [
            (en_freq(), Language::English),
            (he_freq(), Language::Hebrew),
        ] {
            let mut checked = 0;
            let mut repaired = 0;
            freq.for_each_with_prefix("", |word, rank| {
                if rank > 5000
                    || word.chars().count() <= SHORT_MAX
                    || !word.chars().all(|c| match lang {
                        Language::English => c.is_ascii_lowercase(),
                        Language::Hebrew => ('א'..='ת').contains(&c),
                    })
                {
                    return;
                }
                checked += 1;
                assert_eq!(convert(word), word);
                let typed = crate::keymap::convert_selection(word);
                let result = convert(&typed);
                if result != typed {
                    assert_eq!(result, word, "typed {typed}");
                    repaired += 1;
                }
            });
            assert!(
                checked > 2500 && repaired * 100 >= checked * 90,
                "{lang:?}: repaired {repaired} of {checked}"
            );
        }
    }
}
