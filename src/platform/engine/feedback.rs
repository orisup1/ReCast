//! Geometry stays native. The engine decides which characters changed and
//! what the next undo gesture would restore, using only the verified edit.
use super::{reading, LastFix, Platform, Selection, DOUBLE_TAP_WINDOW};
use crate::types::{hidden_control, Language, MAX_WORD_KEYS};
use std::time::{Duration, Instant};

pub struct UndoPreview {
    pub original: String,
    pub start: isize,
    pub expected: String,
    pub expires: Instant,
}

pub struct Feedback {
    pub ranges: Vec<Selection>,
    pub undo: bool,
    pub switched: Option<Language>,
    pub preview: Option<UndoPreview>,
}

// A native offset counts Unicode scalars for AT-SPI and UTF-16 units for
// Edit/RichEdit and AX. Never add a UTF-8 byte count to an editor position.
fn units(text: &str) -> isize {
    if cfg!(target_os = "linux") {
        text.chars().count() as isize
    } else {
        text.encode_utf16().count() as isize
    }
}

impl Feedback {
    pub fn badge(&self) -> Option<&'static str> {
        self.switched.map(|lang| match lang {
            Language::English => "EN",
            Language::Hebrew => "HE",
        })
    }

    pub(super) fn edit(
        start: isize,
        text: &str,
        spelling_from: Option<&str>,
        undo: bool,
        switched: Option<Language>,
    ) -> Option<Self> {
        if start < 0
            || text.chars().any(hidden_control)
            || spelling_from.is_some_and(|word| word.chars().any(hidden_control))
        {
            return None;
        }
        let (prefix, word) = crate::platform::correction_word(text)?;
        let start = start.checked_add(units(prefix))?;
        let parts = match spelling_from.and_then(crate::platform::correction_word) {
            Some((_, original)) => changed_parts(original, word),
            None => vec![(0, word)],
        };
        if parts.is_empty() {
            return None;
        }
        let mut ranges = Vec::with_capacity(parts.len());
        for (offset, part) in parts {
            let start = start.checked_add(units(&word[..offset]))?;
            let length = units(part);
            start.checked_add(length)?;
            ranges.push(Selection {
                start,
                length,
                text: part.into(),
            });
        }
        Some(Self {
            ranges,
            undo,
            switched,
            preview: None,
        })
    }

    pub(super) fn before_undo<P: Platform>(fix: &LastFix<P>) -> Option<Self> {
        let start = isize::try_from(fix.native_position?.get() - 1).ok()?;
        let word = fix.expected.strip_suffix(' ').unwrap_or(&fix.expected);
        // Long expansions aren't a word-sized UI target. Never reveal
        // arbitrary selected text, manual conversion cycles or unverified edits.
        if fix.converts_on_double_tap()
            || fix.restore.len() > MAX_WORD_KEYS
            || word.chars().count() > MAX_WORD_KEYS
            || fix.suffix.chars().any(hidden_control)
        {
            return None;
        }
        let original = reading::<P>(&fix.restore, fix.restore_layout);
        if original.is_empty()
            || original.chars().count() != fix.restore.len()
            || original.chars().any(hidden_control)
            || original == word
        {
            return None;
        }
        let mut feedback = Self::edit(start, word, None, true, None)?;
        feedback.preview = Some(UndoPreview {
            original,
            start,
            expected: format!("{}{}", fix.expected, fix.suffix),
            expires: Instant::now() + DOUBLE_TAP_WINDOW,
        });
        Some(feedback)
    }

    pub fn remaining(&self) -> Duration {
        self.preview
            .as_ref()
            .map_or(Duration::from_millis(650), |p| {
                p.expires.saturating_duration_since(Instant::now())
            })
    }
}

// Isolate the changed middle first. For separate edits use a bounded alignment
// so letters between them stay clear. A swap marks both letters. A deletion
// has no remaining glyph, so mark one surviving letter at the join.
fn changed_parts<'a>(before: &str, after: &'a str) -> Vec<(usize, &'a str)> {
    let prefix = crate::platform::shared_prefix(before, after).len();
    let (old, new) = (&before[prefix..], &after[prefix..]);
    let suffix = old
        .chars()
        .rev()
        .zip(new.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let old = &old[..old.len() - suffix];
    let new = &new[..new.len() - suffix];
    if new.is_empty() {
        if old.is_empty() {
            return Vec::new();
        }
        return deletion_neighbor(after, prefix);
    }
    if old.is_empty()
        || new.chars().count() <= 2
        || old.chars().count() > MAX_WORD_KEYS
        || new.chars().count() > MAX_WORD_KEYS
    {
        return vec![(prefix, new)];
    }
    let a: Vec<_> = old.chars().collect();
    let b: Vec<_> = new.chars().collect();
    let mut costs = [[0u8; MAX_WORD_KEYS + 1]; MAX_WORD_KEYS + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            costs[i][j] = if i == 0 || j == 0 {
                (i + j) as u8
            } else {
                let replace = costs[i - 1][j - 1] + u8::from(a[i - 1] != b[j - 1]);
                replace.min(1 + costs[i - 1][j].min(costs[i][j - 1]))
            };
        }
    }
    let (mut i, mut j) = (a.len(), b.len());
    let mut marked = [false; MAX_WORD_KEYS];
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && costs[i][j] == costs[i - 1][j - 1] + u8::from(a[i - 1] != b[j - 1]) {
            i -= 1;
            j -= 1;
            marked[j] = a[i] != b[j];
        } else if j > 0 && costs[i][j] == 1 + costs[i][j - 1] {
            j -= 1;
            marked[j] = true;
        } else {
            i -= 1;
        }
    }
    let mut parts = Vec::new();
    let mut run = None;
    for (index, (pos, c)) in new.char_indices().enumerate() {
        if marked[index] {
            let start = *run.get_or_insert(pos);
            if index + 1 == b.len() || !marked[index + 1] {
                parts.push((prefix + start, &new[start..pos + c.len_utf8()]));
                run = None;
            }
        }
    }
    if parts.is_empty() {
        return deletion_neighbor(after, prefix);
    }
    parts
}

fn deletion_neighbor(after: &str, prefix: usize) -> Vec<(usize, &str)> {
    after[..prefix]
        .char_indices()
        .next_back()
        .or_else(|| after.char_indices().next())
        .map(|(i, c)| vec![(i, &after[i..i + c.len_utf8()])])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlays_refuse_hidden_text_in_either_direction() {
        for text in [
            "ab\u{202e}cd",
            "\u{2068}word",
            "ש\u{200b}לום",
            "abc\tdef",
            "abc\0def",
        ] {
            assert!(Feedback::edit(0, text, None, false, None).is_none());
            assert!(Feedback::edit(0, "word", Some(text), false, None).is_none());
        }
        let marked = Feedback::edit(0, "שָׁלוֹם!", None, false, None).unwrap();
        assert_eq!(marked.ranges[0].text, "שָׁלוֹם");
    }

    #[test]
    fn spelling_marks_only_changes_and_respects_native_offsets() {
        for (before, after, parts) in [
            ("recieve", "receive", vec![(3, "ei")]),
            ("keyboad", "keyboard", vec![(6, "r")]),
            ("wierdlyy", "weirdly", vec![(1, "ei")]),
            ("acbdeX", "abcdeY", vec![(1, "bc"), (5, "Y")]),
            ("תודדה", "תודה", vec![(2, "ד")]),
            ("couldnot", "could not", vec![(5, " ")]),
            ("xxhello", "hello", vec![(0, "h")]),
            ("aXbcdYf", "abcdf", vec![(0, "a")]),
            ("same", "same", vec![]),
        ] {
            let feedback = Feedback::edit(0, after, Some(before), false, None);
            let actual: Vec<_> = feedback
                .iter()
                .flat_map(|f| &f.ranges)
                .map(|r| (r.start, r.text.as_str()))
                .collect();
            assert_eq!(actual, parts, "{before}");
        }
        let f = Feedback::edit(7, "🙂[תודה]!", Some("🙂[תודדה]!"), false, None).unwrap();
        assert_eq!(f.ranges[0].start, 7 + units("🙂[תו"));
        let f = Feedback::edit(7, "🙂[תודה]!", None, false, Some(Language::Hebrew)).unwrap();
        assert_eq!(f.ranges[0].text, "תודה");
        assert_eq!(f.ranges[0].length, 4);
        assert_eq!(
            f.ranges[0].start,
            if cfg!(target_os = "linux") { 9 } else { 10 }
        );
        assert!(Feedback::edit(-1, "[word]", None, true, None).is_none());
        assert!(Feedback::edit(isize::MAX, "word", None, true, None).is_none());
        assert!(Feedback::edit(0, "?!", None, true, None).is_none());
    }
}
