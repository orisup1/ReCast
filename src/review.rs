//! Offline draft review. Every proposal refers to the original UTF-8 input.
//! Choosing an edit never silently changes the evidence for another one.

use crate::complete::{has_abbreviation, PhraseContext};
use crate::dictionary::{rescue, History};
use crate::types::{Language, MAX_WORD_KEYS};
use std::ops::Range;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};

#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) mod native;

pub(crate) const EXAMPLE: &str = "Please send me the lnik. I did not recieve it.\nSee you soon, akuo guko!\nשלחתי לך קישיר.\n\ngoodmorning everyone.";
const HEADER: &str = "line\tcolumn\tstart_byte\tend_byte\tfrom\tto\tkind";
const PAGE: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Layout,
    Spelling,
    Spacing,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Layout, Self::Spelling, Self::Spacing];
    fn label(self) -> &'static str {
        match self {
            Self::Layout => "Layout",
            Self::Spelling => "Spelling",
            Self::Spacing => "Spacing",
        }
    }
}

struct Change {
    span: Range<usize>,
    replacement: String,
    kind: Kind,
    line: usize,
    column: usize,
    selected: bool,
}

struct Review {
    source: Arc<str>,
    changes: Vec<Change>,
    page: usize,
}

fn word_in(token: &str) -> Option<(&str, usize, Language)> {
    if token.chars().count() > MAX_WORD_KEYS {
        return None;
    }
    let left = token.trim_start_matches(['(', '[', '{', '"', '“', '‘', '«', '\'']);
    let start = token.len() - left.len();
    let word = left.trim_end_matches([
        ')', ']', '}', '"', '”', '’', '»', '!', '?', ':', '…', ',', '.', ';', '\'',
    ]);
    if word.is_empty() {
        return None;
    }
    let language = if word.bytes().all(|c| c.is_ascii_alphabetic())
        && word.bytes().skip(1).all(|c| c.is_ascii_lowercase())
    {
        Language::English
    } else if word.chars().all(|c| ('א'..='ת').contains(&c)) {
        Language::Hebrew
    } else {
        return None;
    };
    if rescue::protected(word)
        || rescue::protected(token)
        || has_abbreviation(left, word.len())
        || has_abbreviation(token, start + word.len())
    {
        return None;
    }
    Some((word, start, language))
}

fn suggest(
    word: &str,
    lang: Language,
    history: &History,
    phrase: &PhraseContext,
) -> Option<(String, Kind)> {
    // Single-letter words supply context, never a rewrite. Pure layout edits
    // must qualify through selection rescue. Never expand abbreviations.
    word.chars().nth(1)?;
    let decision = crate::explain::decision(word, lang, history.run(), Some(phrase)).ok()?;
    let after = decision.after;
    if !matches!(
        decision.rule,
        Some("spelling" | "split" | "layout+spelling")
    ) || after == word
        || after.is_empty()
        || !after
            .chars()
            .all(|c| c.is_ascii_alphabetic() || ('א'..='ת').contains(&c) || matches!(c, ' ' | '\''))
    {
        return None;
    }
    let kind = if after.contains(' ') {
        Kind::Spacing
    } else if after.is_ascii() != word.is_ascii() {
        Kind::Layout
    } else {
        Kind::Spelling
    };
    Some((after, kind))
}

impl Review {
    fn scan(source: Arc<str>, cancelled: &AtomicBool) -> Result<Self, String> {
        if source.len() > crate::platform::engine::MAX_SELECTION_BYTES || source.contains('\0') {
            return Err("Use up to 64 KiB of text without NUL characters.".into());
        }
        let mut changes = Vec::new();
        let mut layouts = rescue::layout_edits(&source).into_iter().peekable();
        let mut history = History::default();
        let mut phrase = PhraseContext::default();
        let mut end = 0;
        let mut tokens = Vec::new();
        rescue::prose_tokens(&source, |token, start| {
            if !token.is_empty() {
                tokens.push((token, start));
            }
        });
        let (mut line, mut column, mut cursor) = (1, 1, 0);
        let mut add = |span: Range<usize>, replacement: String, kind| {
            for c in source[cursor..span.start].chars() {
                if c == '\n' {
                    line += 1;
                    column = 1;
                } else {
                    column += 1;
                }
            }
            cursor = span.start;
            changes.push(Change {
                span,
                replacement,
                kind,
                line,
                column,
                selected: false,
            });
        };
        crate::personal::without_personalization(|| -> Result<(), String> {
            for (token, start) in tokens {
                if cancelled.load(Ordering::Relaxed) {
                    return Err("Review cancelled.".into());
                }
                if !source[end..start]
                    .chars()
                    .all(|c| matches!(c, ' ' | '\t' | '\u{a0}'))
                {
                    history.clear();
                    phrase.clear();
                }
                end = start + token.len();
                if let Some(edit) = layouts.next_if(|edit| edit.range.start < end) {
                    add(edit.range, edit.replacement, Kind::Layout);
                    history.clear();
                    phrase.clear();
                    continue;
                }
                let Some((word, offset, lang)) = word_in(token) else {
                    history.clear();
                    phrase.clear();
                    continue;
                };
                if offset != 0 {
                    history.clear();
                    phrase.clear();
                }
                if let Some((after, kind)) = suggest(word, lang, &history, &phrase) {
                    let from = start + offset;
                    add(from..from + word.len(), after, kind);
                }
                if offset + word.len() == token.len() {
                    history.observe_visible(word);
                    phrase.observe(word, false);
                } else {
                    history.clear();
                    phrase.clear();
                }
            }
            Ok(())
        })?;
        Ok(Self {
            source,
            changes,
            page: 0,
        })
    }

    fn render(&self) -> String {
        let mut output = String::with_capacity(self.source.len());
        let mut cursor = 0;
        for change in self.changes.iter().filter(|c| c.selected) {
            output.push_str(&self.source[cursor..change.span.start]);
            output.push_str(&change.replacement);
            cursor = change.span.end;
        }
        output.push_str(&self.source[cursor..]);
        output
    }

    /// Translate original byte offsets into the selected result. Native
    /// controls and egui convert this range to their own cursor units.
    fn rendered_span(&self, index: usize) -> Range<usize> {
        let change = &self.changes[index];
        let start = self.changes[..index]
            .iter()
            .filter(|c| c.selected)
            .fold(change.span.start, |at, c| {
                at - c.span.len() + c.replacement.len()
            });
        let len = if change.selected {
            change.replacement.len()
        } else {
            change.span.len()
        };
        start..start + len
    }

    fn row(&self, c: &Change) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            c.line,
            c.column,
            c.span.start,
            c.span.end,
            &self.source[c.span.clone()],
            c.replacement,
            c.kind.label().to_ascii_lowercase()
        )
    }

    fn report(&self) -> String {
        use std::fmt::Write;
        let mut out = format!("{HEADER}\n");
        for change in &self.changes {
            writeln!(out, "{}", self.row(change)).unwrap();
        }
        out
    }

    // Retained report lines are a filter, never replacement instructions.
    fn apply(mut self, report: &str) -> Result<String, String> {
        let mut rows = report.trim_start_matches('\u{feff}').lines();
        if rows.next() != Some(HEADER) {
            return Err("Expected the original --review header.".into());
        }
        let mut rows = rows.enumerate().peekable();
        for i in 0..self.changes.len() {
            if rows.peek().is_none() {
                break;
            }
            let fresh = self.row(&self.changes[i]);
            self.changes[i].selected = rows.next_if(|(_, row)| *row == fresh).is_some();
        }
        if let Some((index, _)) = rows.next() {
            return Err(format!("Review line {} does not match the current suggestions in order. Run --review again.", index+2));
        }
        Ok(self.render())
    }

    fn summary(&self) -> String {
        if self.changes.is_empty() {
            return "No changes suggested".into();
        }
        let chosen = self.changes.iter().filter(|c| c.selected).count();
        format!("{chosen} of {} selected", self.changes.len())
    }

    fn visible(&self) -> Range<usize> {
        let first = self.page * PAGE;
        first..(first + PAGE).min(self.changes.len())
    }

    fn group_action(&self, kind: Kind) -> Option<String> {
        let count = self.changes.iter().filter(|c| c.kind == kind).count();
        let action = if self.all_selected(kind) {
            "Clear"
        } else {
            "Select"
        };
        (count != 0).then(|| format!("{action} {} ({count})", kind.label().to_ascii_lowercase()))
    }

    fn all_selected(&self, kind: Kind) -> bool {
        self.changes
            .iter()
            .filter(|c| c.kind == kind)
            .all(|c| c.selected)
    }

    fn toggle_group(&mut self, kind: Kind) {
        let value = !self.all_selected(kind);
        for c in self.changes.iter_mut().filter(|c| c.kind == kind) {
            c.selected = value;
        }
    }

    fn select(&mut self, selected: bool) {
        for change in &mut self.changes {
            change.selected = selected;
        }
    }
}

pub(crate) fn command(text: String, report: Option<&str>) -> Result<String, String> {
    let review = Review::scan(text.into(), &AtomicBool::new(false))?;
    match report {
        Some(rows) => review.apply(rows),
        None => Ok(review.report()),
    }
}

struct Job {
    cancelled: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<Review, String>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Workspace {
    draft: String,
    job: Option<Job>,
    review: Option<Review>,
    error: String,
}

impl Workspace {
    fn start(&mut self, wake: impl FnOnce() + Send + 'static) {
        self.error.clear();
        if self.draft.trim().is_empty() {
            self.error = "Enter a draft first.".into();
            return;
        }
        if self.draft.len() > crate::platform::engine::MAX_SELECTION_BYTES
            || self.draft.contains('\0')
        {
            self.error = "Use up to 64 KiB of text without NUL characters.".into();
            return;
        }
        let text = Arc::from(self.draft.as_str());
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let (tx, result) = mpsc::channel();
        match std::thread::Builder::new()
            .name("recast-review".into())
            .spawn(move || {
                if tx.send(Review::scan(text, &stop)).is_ok() {
                    wake();
                }
            }) {
            Ok(_) => self.job = Some(Job { cancelled, result }),
            Err(e) => self.error = format!("Could not start review. {e}"),
        }
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else {
            return;
        };
        match job.result.try_recv() {
            Ok(Ok(review)) => self.review = Some(review),
            Ok(Err(e)) => self.error = e,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.error = "Review stopped unexpectedly.".into()
            }
        }
        self.job = None;
    }

    fn editing(&self) -> bool {
        self.job.is_none() && self.review.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(text: &str) -> Review {
        Review::scan(Arc::from(text), &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn bilingual_changes_use_original_positions_and_preserve_frames() {
        let input = "🙂  See (akuo guko),\r\n“recieve!”\tgoodmorning. יקךךם";
        let mut review = scan(input);
        assert_eq!(review.render(), input);
        assert_eq!(review.visible(), 0..4);
        assert_eq!(review.summary(), "0 of 5 selected");
        assert!(review.report().contains("1\t9\t11\t15\takuo\tשלום\tlayout"));
        assert!(review.report().contains("2\t2\t"));
        assert!(review
            .report()
            .contains("goodmorning\tgood morning\tspacing"));
        review.select(true);
        assert_eq!(
            review.render(),
            "🙂  See (שלום עולם),\r\n“receive!”\tgood morning. hello"
        );
        review.page = 1;
        assert_eq!(review.visible(), 4..5);
        // Locate must follow both expanding and shrinking replacements.
        for mask in 0..32 {
            for (i, c) in review.changes.iter_mut().enumerate() {
                c.selected = mask & (1 << i) != 0;
            }
            let output = review.render();
            for (i, c) in review.changes.iter().enumerate() {
                let expected = if c.selected {
                    &c.replacement
                } else {
                    &input[c.span.clone()]
                };
                assert_eq!(&output[review.rendered_span(i)], expected);
            }
        }
        review.select(false);
        assert_eq!(review.render(), input);
    }

    #[test]
    fn select_by_type_spans_pages_and_preserves_unrelated_choices() {
        let mut review = scan("akuo. recieve. goodmorning. recieve. akuo.");
        assert_eq!(
            review.group_action(Kind::Layout).unwrap(),
            "Select layout (2)"
        );
        review.changes[1].selected = true;
        review.toggle_group(Kind::Layout);
        assert_eq!(
            review.render(),
            "שלום. receive. goodmorning. recieve. שלום."
        );
        assert_eq!(
            review.group_action(Kind::Layout).unwrap(),
            "Clear layout (2)"
        );
        review.toggle_group(Kind::Layout);
        assert_eq!(
            review.render(),
            "akuo. receive. goodmorning. recieve. akuo."
        );
        review.toggle_group(Kind::Spelling);
        assert_eq!(
            review.render(),
            "akuo. receive. goodmorning. receive. akuo."
        );
    }

    #[test]
    fn context_includes_articles_and_stops_at_code_or_sentences() {
        let mut review = scan("we booked a fliht.\nשלחתי לך קישיר.");
        review.select(true);
        assert_eq!(review.render(), "we booked a flight.\nשלחתי לך קישור.");
        for boundary in [". ", "\n", " `skipped` ", " https://example.org "] {
            assert!(!scan(&format!("we booked a{boundary}fliht"))
                .report()
                .contains("\tflight\t"));
        }
    }

    #[test]
    fn prose_only_and_no_abbreviation_or_code_rewrites() {
        let text = "akuo@example.org https://recieve.org foo_bar #recieve /recieve אבגabc reCieve\n`recieve akuo`\n~~~text\nakuo guko\n~~~\n```\ngoodmorning\n```";
        assert!(scan(text).changes.is_empty());
        assert!(scan("tbh").changes.is_empty());
        assert!(Review::scan("recieve".into(), &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn applying_rows_is_a_filter_and_never_executes_edited_text() {
        let input = "recieve  akuo\r\n";
        let report = scan(input).report();
        let rows: Vec<_> = report.lines().collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            scan(input)
                .apply(&format!("{HEADER}\n{}\n", rows[2]))
                .unwrap(),
            "recieve  שלום\r\n"
        );
        assert_eq!(scan(input).apply(HEADER).unwrap(), input);
        assert_eq!(scan(input).apply(&report).unwrap(), "receive  שלום\r\n");
        for invalid in [
            report.replace("receive", "replace"),
            format!("{report}{}", rows[2]),
            format!("{HEADER}\n{}\n{}", rows[2], rows[1]),
            "invalid".into(),
        ] {
            assert!(scan(input).apply(&invalid).is_err());
        }
        assert!(scan("x recieve  akuo\r\n").apply(&report).is_err());
    }

    #[test]
    fn cancelled_job_cannot_publish_into_a_new_review() {
        let mut workspace = Workspace {
            draft: EXAMPLE.into(),
            ..Default::default()
        };
        workspace.start(|| {});
        let cancelled = workspace.job.take().unwrap().cancelled.clone();
        assert!(cancelled.load(Ordering::Relaxed));
        workspace.draft = "recieve".into();
        let (tx, rx) = mpsc::channel();
        workspace.start(move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        workspace.poll();
        assert_eq!(workspace.review.unwrap().render(), "recieve");
    }
}
