//! Shared search for a shortcut and the offline preview. No editor, focus,
//! keyboard layout or injection calls belong here.

use super::word_buffer::hebrew_char;
use super::{reading, AppState, Platform, Typed};
use crate::complete::PhraseContext;
use crate::dictionary::{self, Dict, Fix};
use crate::types::Language;
use std::collections::HashSet;

impl<P: Platform> AppState<P> {
    /// Snapshot only the words immediately before this exact suffix. The
    /// automatic language history can lag a rapid tap, or deliberately omit
    /// declarations such as "let me". Never feed these keys into learning.
    pub(super) fn phrase_prefix(
        &self,
        keys: &[Typed<P::Key>],
        spaces: &[Typed<P::Key>],
        lang: Language,
    ) -> String {
        let suffix = keys.len() + spaces.len();
        let since_write = self.text_presses.wrapping_sub(self.last_write);
        let available = self.tracked_text.len().min(since_write as usize);
        if available <= suffix || self.practice || self.mode != crate::config::AppMode::Full {
            return String::new();
        }
        let end = self.tracked_text.len() - suffix;
        if !self.tracked_text.range(end..).eq(keys.iter().chain(spaces))
            || !P::is_terminator(self.tracked_text[end - 1].key)
        {
            return String::new();
        }
        // Bound the snapshot and discard a possibly truncated first word.
        let limit = crate::types::MAX_WORD_KEYS;
        let start = end - (available - suffix).min(limit);
        let mut text = String::with_capacity(end - start);
        let mut truncated = available - suffix > limit;
        for &key in self.tracked_text.range(start..end) {
            if truncated {
                truncated = !P::is_terminator(key.key);
            } else if key.shift && P::is_terminator(key.key) {
                text.clear();
            } else if let Some(c) = super::word_buffer::visible_char::<P>(key, lang) {
                text.push(c);
            } else {
                text.clear();
                truncated = true;
            }
        }
        text
    }
}

pub(super) enum Request<'a> {
    Spelling,
    Completion { finished: bool, before: &'a str },
}

pub(super) struct Search<'a> {
    pub en_dict: Dict,
    pub he_dict: Dict,
    pub context: Option<&'a PhraseContext>,
    pub request: Request<'a>,
}

impl Search<'_> {
    fn dict(&self, lang: Language) -> Dict {
        match lang {
            Language::English => self.en_dict,
            Language::Hebrew => self.he_dict,
        }
    }

    pub(super) fn offers<P: Platform>(
        &self,
        keys: &[Typed<P::Key>],
        visible: &str,
        lang: Language,
    ) -> (Vec<String>, Vec<Language>) {
        let (start, end) = dictionary::frame_bounds_for_layout(visible, lang);
        let framed: Vec<_> = keys
            .iter()
            .copied()
            .enumerate()
            .map(|(index, key)| (key, index < start || index >= end))
            .collect();
        let character = |(typed, wrapper): (Typed<P::Key>, bool), target| {
            let layout = if wrapper { lang } else { target };
            match layout {
                Language::English => P::english_char(typed.key, typed.shift),
                Language::Hebrew => (!typed.shift
                    || P::english_char_plain(typed.key).is_some_and(|c| !c.is_ascii_alphabetic()))
                .then(|| hebrew_char::<P>(typed))
                .flatten(),
            }
        };
        let offers = |target| {
            let candidates = match self.request {
                Request::Spelling => dictionary::correction_candidates,
                Request::Completion { .. } => dictionary::all_completion_candidates,
            };
            candidates(
                &framed,
                |key| character(key, target),
                |(typed, _): (Typed<P::Key>, bool)| typed.shift,
                self.dict(target),
                Some(target),
                self.context,
            )
            .into_iter()
            .filter(|word| P::retype_completion(word, target).is_some())
            .collect::<Vec<_>>()
        };
        let mut local = offers(lang);
        let prefix = visible.to_lowercase();
        let abbreviation = dictionary::completion_abbreviation(&prefix, lang);
        let strong = self.dict(lang).contains(&prefix)
            || abbreviation.as_ref().is_some_and(|(key, expansion)| {
                let text = format!("{}{expansion}{}", &prefix[..key.start], &prefix[key.end..]);
                P::retype_completion(&text, lang).is_some()
            })
            || local
                .iter()
                .any(|word| dictionary::completion_matches_prefix(&prefix, &word.to_lowercase()));
        let mut layouts = vec![lang; local.len()];
        let Request::Completion { finished, before } = self.request else {
            if !strong {
                if let Some(repair) = self.other_layout_repair::<P>(keys, lang) {
                    local.insert(0, repair);
                    layouts.insert(0, lang.other());
                }
            }
            return (local, layouts);
        };

        // Shared identifiers belong to the active layout. In the other layout
        // require a literal prefix and never invent a multi-word continuation.
        if let Some(alternate_prefix) = framed
            .iter()
            .copied()
            .map(|typed| character(typed, lang.other()))
            .collect::<Option<String>>()
        {
            let alternate_prefix = alternate_prefix.to_lowercase();
            let seen: HashSet<_> = local.iter().map(String::as_str).collect();
            let alternate: Vec<_> = offers(lang.other())
                .into_iter()
                .filter(|word| {
                    !seen.contains(word.as_str())
                        && dictionary::completion_matches_prefix(
                            &alternate_prefix,
                            &word.to_lowercase(),
                        )
                })
                .collect();
            if !alternate.is_empty() {
                let at = if strong { local.len() } else { 0 };
                layouts.splice(at..at, std::iter::repeat_n(lang.other(), alternate.len()));
                local.splice(at..at, alternate);
            }
        }
        // Rank the two layouts first. Even a dictionary word can have no
        // longer local candidates, leaving the first tap to the other layout.
        if abbreviation.is_none() && visible.chars().count() == keys.len() {
            crate::complete::phrases::add(
                &mut local,
                &mut layouts,
                visible,
                lang,
                before,
                finished,
                |text| P::retype_completion(text, lang).is_some(),
            );
        }
        (local, layouts)
    }

    // A spelling request can also be a typo in the other layout. Reuse the
    // ordinary confidence and punctuation rules, without switching anything
    // until the user actually chooses the offer. Never offer a partial suffix.
    fn other_layout_repair<P: Platform>(
        &self,
        keys: &[Typed<P::Key>],
        lang: Language,
    ) -> Option<String> {
        let outcome = crate::personal::without_personalization(|| {
            dictionary::check_and_correct_in_context(
                keys,
                |t| P::english_char(t.key, t.shift),
                hebrew_char::<P>,
                |t| t.shift,
                crate::dictionary::Run::default(),
                self.en_dict,
                self.he_dict,
                Some(lang),
                false,
                self.context,
                |_| crate::layout::LayoutSwitch::Switched,
            )
        });
        match outcome.fix? {
            Fix::Layout {
                start: 0,
                text,
                lang: target,
            }
            | Fix::LayoutSpelling { text, lang: target }
                if target == lang.other() && P::retype_completion(&text, target).is_some() =>
            {
                Some(text)
            }
            _ => None,
        }
    }
}

pub(crate) fn preview_completions(
    word: &str,
    lang: Language,
    context: &PhraseContext,
    before: &str,
    finished: bool,
) -> Result<Vec<(String, Language)>, String> {
    #[cfg(target_os = "linux")]
    use crate::platform::linux::Linux as Native;
    #[cfg(target_os = "macos")]
    use crate::platform::macos::Mac as Native;
    #[cfg(target_os = "windows")]
    use crate::platform::windows::Windows as Native;

    let keys = Native::retype_completion(word, lang)
        .map(|text| Native::buffer_after(&text, lang))
        .filter(|keys| reading::<Native>(keys, lang) == word)
        .ok_or("Unsupported character for this layout")?;
    let (words, layouts) = Search {
        en_dict: dictionary::en_dict(),
        he_dict: dictionary::he_dict(),
        context: Some(context),
        request: Request::Completion { finished, before },
    }
    .offers::<Native>(&keys, word, lang);
    Ok(words
        .into_iter()
        .zip(layouts)
        .take(crate::complete::MAX_CANDIDATES)
        .collect())
}
