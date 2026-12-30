//! Exact missing-space repairs. The build script chooses candidate phrases.
//! Live settings, word rules and the visible layout decide whether to use one.

use super::{
    blob, matches_hebrew, Case, Config, Dict, Freq, Language, Plan, PlanningResult, Reading,
};

#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub reading: Reading<'a>,
    pub lang: Language,
    pub dict: Dict,
    pub freq: Freq,
}

impl Input<'_> {
    fn recognized(self) -> bool {
        let word = self.reading.word;
        match self.lang {
            Language::English => self.dict.contains(word),
            Language::Hebrew => matches_hebrew(word, self.dict),
        }
    }

    fn protected(self) -> bool {
        let word = self.reading.word;
        crate::complete::ignored(word)
            || crate::complete::learned(word)
            || crate::complete::suppressed(word)
            || crate::complete::has_abbreviation(self.reading.full, word.len())
            || crate::personal::personal_count(word).is_some_and(|count| count >= 2)
    }

    fn prose(self, case: Case) -> bool {
        (case == Case::Lower || (self.lang == Language::English && case == Case::Title))
            && self
                .reading
                .tail
                .bytes()
                .all(|c| b".,!?:;)]}\"'".contains(&c))
    }
}

struct Phrase {
    text: &'static str,
    source: &'static str,
}

impl Phrase {
    fn lookup(input: Input) -> Option<Self> {
        let (text, source) = blob::spacing_row(input.reading.word)?;
        // Never let a guess for the other script through, even if a keymap
        // supplies the visible letter unchanged in both readings.
        (text.is_ascii() == (input.lang == Language::English)).then_some(Self { text, source })
    }

    fn curated(&self) -> bool {
        matches!(self.source, "curated" | "reviewed")
    }

    fn known(&self, input: Input) -> bool {
        // Some reviewed run-ons (including "alot") appear in the raw
        // frequency sample. Never infer such an exception from counts.
        input.recognized()
            || (self.source != "reviewed" && input.freq.rank(input.reading.word).is_some())
    }

    fn supported(&self, target: Input, max_rank: u32) -> bool {
        self.text.split(' ').all(|part| {
            target.dict.contains(part)
                && target.freq.rank(part).is_some_and(|rank| rank <= max_rank)
        })
    }
}

/// Use only the keys up to the last visible letter. A comma or period in the
/// sentence tail may be a Hebrew letter on the other keyboard. It must never
/// extend a phrase or disappear during a switch.
fn alternate<'a>(visible: Input, mut other: Input<'a>) -> Option<(Phrase, Input<'a>)> {
    let source = visible.reading.word;
    let keys = source.chars().count();
    if keys < 6 {
        return None;
    }
    let text = other.reading.full;
    let end = if visible.reading.tail.is_empty() {
        text.len()
    } else {
        super::byte_at_char(text, keys)
    };
    other.reading = Reading::new(text, end);
    let phrase = Phrase::lookup(other)?;
    // A switch plus new word boundaries requires a curated phrase, not
    // statistical evidence alone. Comma is the Hebrew tav key, W is geresh.
    if !phrase.curated()
        || keys != other.reading.word.chars().count()
        || !source.chars().all(|c| match visible.lang {
            Language::English => c.is_ascii_lowercase() || c == ',',
            Language::Hebrew => matches!(c, 'א'..='ת' | '׳' | '\''),
        })
        || visible.recognized()
        || visible.freq.rank(source).is_some()
    {
        return None;
    }
    Some((phrase, other))
}

pub(super) fn plan(
    visible: Input,
    other: Input,
    case: Case,
    layout_only: bool,
    details: &mut String,
) -> Option<PlanningResult> {
    let (phrase, target) = if let Some(phrase) = Phrase::lookup(visible) {
        (phrase, visible)
    } else {
        alternate(visible, other)?
    };
    // A plausible complete phrase also vetoes destructive prefix removal.
    // In particular, "thisis" could mean "this is" or "thesis". Let the
    // spelling shortcut offer both instead of silently choosing either one.
    if layout_only {
        return Some(PlanningResult::kept(
            "Layout-only mode preserves joined words",
        ));
    }
    let config = Config::global();
    let spaces = phrase.text.matches(' ').count();
    let switch = target.lang != visible.lang;
    let blocked = if phrase.known(target) {
        "The whole word is recognized"
    } else if !config.split_enabled {
        "Fix merged words is off"
    } else if !config.automatic_spelling_enabled() {
        "Automatic spelling is off"
    } else if spaces > usize::from(config.spell_max_dist) {
        "Adding these spaces exceeds the spelling edit limit"
    } else if visible.reading.word.chars().count() < config.spell_min_len {
        "Word is shorter than the spelling minimum"
    } else if !visible.prose(case) || (switch && case != Case::Lower) {
        "Protected word with unusual capitalization or punctuation"
    } else if visible.protected() || (switch && target.protected()) {
        "A saved rule or personal word protects the original"
    } else if !phrase.curated() && phrase.source != "measured" {
        "Possible phrase, available in spelling suggestions"
    } else if !phrase.supported(target, config.spell_max_rank) {
        "A word failed the dictionary or frequency check"
    } else {
        let lang = target.lang;
        details.push_str(&format!(
            "\nMatched a {} {lang:?} phrase ({:?}). Every letter matches the {} layout.",
            phrase.source,
            phrase.text,
            if switch { "alternate" } else { "current" }
        ));
        return Some(PlanningResult::accepted(Plan::Space {
            lang,
            phrase: phrase.text,
        }));
    };
    details.push_str(&format!("\n{blocked}."));
    if !switch && suggestion(visible, case).is_some() {
        details.push_str(&format!(" Spelling suggestions include {:?}.", phrase.text));
    }
    Some(PlanningResult::kept(blocked))
}

/// An explicit request may reconsider a known compound, but only for curated
/// phrases. A measured split must not displace its normal offers.
pub(super) fn suggestion(input: Input, case: Case) -> Option<&'static str> {
    let phrase = Phrase::lookup(input)?;
    (input.prose(case)
        && (phrase.curated() || !phrase.known(input))
        && !crate::complete::has_abbreviation(input.reading.full, input.reading.word.len())
        && phrase.supported(input, u32::MAX))
    .then_some(phrase.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictionary::{correction_candidates, en_dict, en_freq, he_dict, he_freq};
    use crate::explain::preview;
    use Language::{English, Hebrew};

    #[test]
    fn every_index_entry_is_an_exact_unique_spacing_of_its_key() {
        let mut previous = "";
        let mut automatic = [0; 2];
        let mut explicit = [0; 2];
        for row in recast_data::SPACING.lines() {
            let mut fields = row.split('\t');
            let word = fields.next().unwrap();
            let phrase = fields.next().unwrap();
            let evidence = fields.next().unwrap();
            assert!(fields.next().is_none());
            assert!(matches!(
                evidence,
                "curated" | "reviewed" | "measured" | "manual"
            ));
            assert!(previous < word);
            previous = word;
            assert_eq!(blob::spacing_row(word), Some((phrase, evidence)));
            assert_eq!(phrase.replace(' ', ""), word);
            assert!((2..=4).contains(&phrase.split(' ').count()));
            assert!(phrase.chars().count() <= crate::types::MAX_WORD_KEYS);
            let (language, dict, freq) = if word.is_ascii() {
                assert!(word.bytes().all(|b| b.is_ascii_lowercase()));
                (English, en_dict(), en_freq())
            } else {
                assert!(word.chars().all(|c| ('א'..='ת').contains(&c)));
                (Hebrew, he_dict(), he_freq())
            };
            let source = Input {
                reading: Reading::of(word),
                lang: language,
                dict,
                freq,
            };
            let index = usize::from(language == Hebrew);
            let entry = Phrase::lookup(source).unwrap();
            assert!(entry.supported(source, u32::MAX), "{phrase}");
            if suggestion(source, Case::Lower).is_some() {
                explicit[index] += 1;
            }
            let (actual, _, details) = preview(word, language, None).unwrap();
            if evidence == "manual" || entry.known(source) {
                assert_eq!(actual, word, "{details}");
            } else {
                assert_eq!(actual, phrase, "{details}");
                automatic[index] += 1;
            }
        }
        eprintln!("Spacing coverage EN/HE. Automatic {automatic:?}, explicit {explicit:?}");
        assert!(automatic[0] >= 650 && automatic[1] >= 80);
        assert!(explicit[0] >= 3000 && explicit[1] >= 700);
    }

    #[test]
    fn ambiguous_segmentations_and_common_typo_neighbors_are_not_inferred() {
        for word in [
            "beatthe",
            "ontothe",
            "percentof",
            "tobeat",
            "uponthe",
            "שלהעם",
        ] {
            assert_eq!(blob::spacing_row(word), None, "{word}");
        }
        // "andmore" can be a one-letter slip for "anymore". Similarly,
        // "thisis" and "thesis", or "איאפשר" and "יאפשר".
        for word in ["andmore", "thisis", "איאפשר"] {
            assert_eq!(blob::spacing_row(word).unwrap().1, "manual");
        }
        for word in [
            "",
            "goodmornin",
            "goodmorning\t",
            "goodmorningx",
            "תודהרבהא",
            "בוקר",
        ] {
            assert!(blob::spacing_row(word).is_none(), "{word}");
        }
    }

    #[test]
    fn protect_whole_words_prefixes_identifiers_and_declarations() {
        for (lang, words) in [
            (English, "database filename goodnight keyboard apart anyone thankyou seeyou GoodMorning GOODMORNING goodMorning goodmorning/ goodmorning.com goodmorning_2 justgoodmorning helloakuoguko thisis andmore Akuoguko akuoGuko Cueryuc"),
            (Hebrew, "אחרכך שבתשלום מהשלומך מהנשמע מהקורה מההעניינים סופשבוע"),
        ] {
            for word in words.split_whitespace() {
                assert_eq!(preview(word, lang, None).unwrap().0, word);
            }
        }
        for word in ["goodmorning", "akuoguko"] {
            assert_eq!(preview(word, English, Some("let mut")).unwrap().0, word);
        }
    }

    #[test]
    fn manual_choices_preserve_case_and_frames_and_reconsider_ambiguous_words() {
        for (lang, word, expected) in [
            (English, "(Goodmorning!)", "(Good morning!)"),
            (English, "Thisis,", "This is,"),
            (English, "thankyou", "thank you"),
            (Hebrew, "שבתשלום", "שבת שלום"),
            (Hebrew, "מהשלומך?", "מה שלומך?"),
            (Hebrew, "מההעניינים", "מה העניינים"),
            (Hebrew, "מהקורה", "מה קורה"),
            (Hebrew, "מהנשמע", "מה נשמע"),
            (Hebrew, "תודהרבה!", "תודה רבה!"),
        ] {
            let keys = word.chars().collect::<Vec<_>>();
            let offers = correction_candidates(
                &keys,
                |c| Some(c.to_ascii_lowercase()),
                |c| c.is_ascii_uppercase(),
                if lang == English {
                    en_dict()
                } else {
                    he_dict()
                },
                Some(lang),
                None,
            );
            assert_eq!(offers.first().map(String::as_str), Some(expected), "{word}");
            assert_eq!(offers.iter().filter(|s| *s == expected).count(), 1);
            if word == "Thisis," {
                assert!(offers.iter().any(|s| s == "Thesis,"), "{offers:?}");
            }
        }
    }
}
