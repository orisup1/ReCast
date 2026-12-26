//! Rank inflected spelling candidates using a related dictionary word.
//! Both languages discount this indirect evidence before candidate scoring.

use super::lexicon::reviewed_repair;
use crate::dictionary::{Dict, Freq};

pub(super) const MIN_DERIVED_WORD_LEN: usize = 8;

fn rank_from_base(base: &str, dict: Dict, freq: Freq) -> Option<u32> {
    let rank = freq.rank(base).filter(|rank| *rank <= 10_000)?;
    dict.contains(base).then(|| (rank * 4).max(10_000))
}

/// An unranked derivative needs an attested dictionary stem. Discount its
/// frequency evidence instead of borrowing the stem's full rank.
pub(super) fn english_derived_rank(word: &str, dict: Dict, freq: Freq) -> Option<u32> {
    if word.len() < MIN_DERIVED_WORD_LEN || !dict.contains(word) || freq.rank(word).is_some() {
        return None;
    }
    let mut best = None;
    let mut consider = |stem: &str| {
        if stem.len() >= 4 && reviewed_repair(stem, dict).is_none() {
            if let Some(rank) = rank_from_base(stem, dict, freq) {
                best = Some(best.map_or(rank, |previous: u32| previous.min(rank)));
            }
        }
    };
    for stem in ["mis", "un", "re", "dis", "non", "over", "under"]
        .iter()
        .filter_map(|prefix| word.strip_prefix(prefix))
    {
        consider(stem);
    }
    for suffix in ["s", "es", "ed", "ing"] {
        if let Some(stem) = word.strip_suffix(suffix) {
            consider(stem);
            if matches!(suffix, "ing" | "ed") {
                consider(&format!("{stem}e"));
                if let [.., a, b] = stem.as_bytes() {
                    if a == b && b"bdgklmnprt".contains(b) {
                        consider(&stem[..stem.len() - 1]);
                    }
                }
            }
        }
    }
    if let Some(stem) = word
        .strip_suffix("ies")
        .or_else(|| word.strip_suffix("ied"))
    {
        consider(&format!("{stem}y"));
    }
    best
}

/// A dropped i in -ation can leave only distant words in the frequency
/// sample. Require a listed noun, its verb, and an inflected verb form.
/// Charge three times the verb rank for the indirect frequency evidence.
pub(super) fn missing_nominal_i(typed: &str, dict: Dict, freq: Freq) -> Option<(String, u32)> {
    let root = typed.strip_suffix("aton")?;
    if root.len() < 5 {
        return None;
    }
    let noun = format!("{root}ation");
    if !dict.contains(&noun) || freq.rank(&noun).is_some() {
        return None;
    }
    let rank = [
        ("ification", "ify"),
        ("ization", "ize"),
        ("cation", "ke"),
        ("ation", "ate"),
    ]
    .into_iter()
    .filter_map(|(suffix, ending)| {
        let verb = format!("{}{ending}", noun.strip_suffix(suffix)?);
        let rank = freq.rank(&verb)?;
        let past = if let Some(stem) = verb.strip_suffix('y') {
            format!("{stem}ied")
        } else {
            format!("{verb}d")
        };
        (verb.len() >= 6
            && dict.contains(&verb)
            && dict.contains(&past)
            && reviewed_repair(&verb, dict).is_none())
        .then_some(rank)
    })
    .min()?;
    Some((noun, rank.checked_mul(3)?.max(10_000)))
}

/// A repeated key can obscure a listed feminine plural whose singular is
/// much more frequent. Only accept the regular ת / ות alternation, with
/// optional definite article. Discount the singular's evidence by half.
pub(super) fn feminine_plural_base(word: &str, dict: Dict, freq: Freq) -> Option<(String, u32)> {
    let plural = word.strip_prefix('ה').unwrap_or(word);
    let stem = plural.strip_suffix("ות")?;
    if stem.chars().count() < 4 || !dict.contains(plural) || freq.rank(plural).is_some() {
        return None;
    }
    let singular = format!("{stem}ת");
    let rank = freq.rank(&singular)?.checked_mul(2)?;
    dict.contains(&singular).then_some((singular, rank))
}

/// Recover the free plural behind plural possessives such as מכתביהם / מכתבים
/// and מחברותיהם / מחברות. Require both surface forms in the dictionary.
pub(super) fn possessive_plural(word: &str, dict: Dict, freq: Freq) -> Option<(String, u32)> {
    let stem = ["יהם", "יהן", "יכם", "יכן", "ינו"]
        .iter()
        .find_map(|ending| word.strip_suffix(ending))?;
    if stem.chars().count() < 3 || !dict.contains(word) {
        return None;
    }
    // ות can belong to the stem itself, as in שירותיהם / שירותים.
    let plural = format!("{stem}ים");
    if let Some(rank) = rank_from_base(&plural, dict, freq) {
        return Some((plural, rank));
    }
    if stem.ends_with("ות") {
        return Some((stem.to_owned(), rank_from_base(stem, dict, freq)?));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inflected_rank_requires_a_listed_form_and_common_stem() {
        for (word, base) in [
            ("pocketing", "pocket"),
            ("computing", "compute"),
            ("programmed", "program"),
            ("remedies", "remedy"),
            ("remedied", "remedy"),
        ] {
            let dict = Dict::of(&[base, word]);
            assert_eq!(
                english_derived_rank(word, dict, Freq::of(&[(base, 3000)])),
                Some(12000)
            );
            assert_eq!(
                english_derived_rank(word, dict, Freq::of(&[(base, 30000)])),
                None
            );
            assert_eq!(
                english_derived_rank(word, Dict::of(&[base]), Freq::of(&[(base, 3000)])),
                None
            );
        }
    }

    #[test]
    fn possessives_use_the_ranked_plural_in_both_ending_patterns() {
        for (word, plural) in [("מכתביהם", "מכתבים"), ("מחברותיהן", "מחברות")]
        {
            let dict = Dict::of(&[word, plural]);
            let freq = Freq::of(&[(plural, 3000)]);
            assert_eq!(
                possessive_plural(word, dict, freq),
                Some((plural.to_owned(), 12000))
            );
            assert_eq!(possessive_plural(word, Dict::of(&[plural]), freq), None);
            assert_eq!(possessive_plural(word, Dict::of(&[word]), freq), None);
        }
        let dict = Dict::of(&["מחברותיהן", "מחברות", "מחברותים"]);
        assert_eq!(
            possessive_plural("מחברותיהן", dict, Freq::of(&[("מחברות", 3_000)])),
            Some(("מחברות".to_owned(), 12_000))
        );
    }
}
