//! Word lists and the decision core.
//!
//! The four lists (English/Hebrew dictionaries and frequency lists) are
//! embedded in the binary in the *prepared* form `build.rs` writes: folded,
//! deduplicated and **sorted**. Sorted is the whole point —
//! it means a lookup is a binary search straight over the embedded bytes,
//! narrowed by small build-time indexes of up to three letters
//! ([`Dict`] / [`Freq`]), so the program never allocates a hash table, never
//! parses anything at startup, and the ~11 MB of word data stays as read-only
//! pages of the executable that the OS can drop under memory pressure rather
//! than ~100 MB of resident heap.

use std::collections::{HashSet, VecDeque};

mod blob;
#[cfg(test)]
pub(crate) mod calibration;
mod filter;
pub(crate) mod quotes;
pub(crate) mod rescue;
pub(crate) mod signature;
mod spacing;
pub use blob::{en_dict, en_freq, he_dict, he_freq, Dict, Freq};

use crate::config::{Config, LanguagePreference};
use crate::types::{Abstain, FixKind, Language};

/// Restore spaces in known phrases or check the final word of a merged token.
/// Set `RECAST_SPLIT=0` to disable this fallback.
fn split_enabled() -> bool {
    Config::global().split_enabled
}

/// Frequency rank of `text` in its language's frequency list, if the word is
/// present (i.e. common enough to appear in the top-N list).
/// English apostrophe forms reuse the folded entry or a possessive's stem.
fn freq_rank(text: &str, lang: Language, en_freq: Freq, he_freq: Freq) -> Option<u32> {
    match lang {
        Language::English => en_freq.rank(text).or_else(|| {
            let stem = english_stem(text)?;
            en_freq
                .rank(&text.replace('\'', ""))
                .or_else(|| text.ends_with("'s").then(|| en_freq.rank(stem)).flatten())
        }),
        Language::Hebrew => he_freq.rank(text),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The language run — what the words before this one were written in.
//
// Every decision below used to be made about one word in isolation, which threw
// away the strongest signal there is: language comes in runs. Nobody writes one
// Hebrew word between two English ones. A key sequence that reads as a real word
// in both layouts is genuinely ambiguous on its own and not ambiguous at all
// after three Hebrew words, and that is precisely the case the tie-break below
// had to be tuned painfully tight for.
//
// The history itself lives in the listener (`platform::engine::AppState`), which
// is the only thing that knows when a word is finished. What reaches the pure
// decision code is this summary, so the decision stays a function of its
// arguments and stays testable.
// ─────────────────────────────────────────────────────────────────────────────

/// How many finished words back the run is remembered. Long enough to establish
/// a language, short enough that a paragraph in the other one takes over
/// quickly.
const RUN_MEMORY: usize = 8;

/// The unbroken run of one language immediately before the word being decided.
///
/// `len` counts only the words at the end of the history that agree, so a run is
/// broken by the first word of the other language rather than diluted by it —
/// "the last eight words were mostly Hebrew" is a much weaker claim than "the
/// last three words were Hebrew", and it is the second one that should move a
/// decision.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Run {
    /// The language of the run, or `None` when there is no history at all.
    pub lang: Option<Language>,
    /// How many words long it is.
    pub len: u8,
}

impl Run {
    /// Whether the run is long enough, and in the right language, to count as
    /// evidence for `lang`.
    fn favours(self, lang: Language) -> bool {
        self.lang == Some(lang) && self.len >= RUN_MIN
    }
}

/// Shortest run that is allowed to influence anything.
///
/// Two rather than one: a single word is the weakest possible evidence, and it
/// is also the word most likely to have been mis-attributed — the run is built
/// out of the pipelines' own conclusions, so letting one of them feed straight
/// back in would let a single wrong call justify the next one.
const RUN_MIN: u8 = 2;

/// The languages of the last few finished words, newest last.
///
/// Only words whose language is actually *knowable* are recorded (see
/// [`observed`]): an unknown token — a name, a handle, a typo nothing matched —
/// is not evidence about the language being written, and pushing a guess for it
/// would turn the run into noise.
#[derive(Default)]
#[allow(dead_code)]
pub struct History {
    recent: VecDeque<Language>,
}

#[allow(dead_code)]
impl History {
    /// Note the language a finished word turned out to be.
    pub fn push(&mut self, lang: Language) {
        self.recent.push_back(lang);
        while self.recent.len() > RUN_MEMORY {
            self.recent.pop_front();
        }
    }

    /// A preview supplies visible words, without the original correction
    /// decisions. Count only unambiguous evidence for the visible reading.
    pub(crate) fn observe_visible(&mut self, word: &str) {
        let alternate = crate::keymap::convert_selection(word);
        let alternate = alternate.trim_end_matches(|c: char| !c.is_alphanumeric());
        let (en, he, visible) = if word.is_ascii() {
            (word, alternate, Language::English)
        } else {
            (alternate, word, Language::Hebrew)
        };
        if observed(en, he, en_dict(), he_dict()) == Some(visible) {
            self.push(visible);
        }
    }

    /// Forget everything. Called when the cursor moves somewhere else — a
    /// click, an arrow key, a new window — because the run is a claim about the
    /// text being written *here*, and it stops being true the moment that is a
    /// different piece of text.
    pub fn clear(&mut self) {
        self.recent.clear();
    }

    /// The run at the end of the history.
    pub fn run(&self) -> Run {
        let mut iter = self.recent.iter().rev();
        let Some(&lang) = iter.next() else {
            return Run::default();
        };
        let len = 1 + iter.take_while(|&&l| l == lang).count();
        Run {
            lang: Some(lang),
            // Saturating rather than wrapping: `RUN_MEMORY` keeps this far
            // inside a `u8` today, and a cast that silently becomes 0 if that
            // ever changes is not worth the byte it saves.
            len: len.min(u8::MAX as usize) as u8,
        }
    }
}

// Homograph tie-break tuning. When a key sequence is a real word in *both*
// layouts we normally keep the current layout; we only override that when the
// OTHER reading is decisively the one the user more likely meant.
//
// At up to four letters, names and abbreviations often collide with valid
// words in the other layout. With no supporting run, require a very common
// target even when ordinary short-word switching is enabled.
const SHORT_HOMOGRAPH_MAX: usize = 4;
const FREQ_COMMON_MAX: u32 = 5_000; // the "other" reading must rank at least this common
const FREQ_RARER_FACTOR: u32 = 10; // and be >= this many times more common than current

/// The same two, for a word arriving at the end of a run in the other language.
const FREQ_COMMON_MAX_RUN: u32 = 20_000;
const FREQ_RARER_FACTOR_RUN: u32 = 2;

/// Homograph tie-break: both `cur_text` (current layout) and `oth_text` (other
/// layout) are real words. Returns `true` when the other reading is decisively
/// more common and should win. Conservative — it fires only when the other
/// reading is a common word AND the current reading is either absent from the
/// frequency list or several times rarer. With empty frequency lists (as in unit
/// tests) it always returns `false`, so the prior "keep current layout"
/// behaviour is unchanged.
///
/// `run` is what the words before this one were written in. A run already in the
/// other language loosens both thresholds: the frequency evidence is then
/// corroborating something rather than carrying the whole decision on its own.
fn other_decisively_more_common(
    cur_text: &str,
    current: Language,
    oth_text: &str,
    other: Language,
    run: Run,
    en_freq: Freq,
    he_freq: Freq,
) -> bool {
    if !Config::global().freq_enabled {
        return false;
    }
    let (common_max, rarer_factor) = if run.favours(other) {
        (FREQ_COMMON_MAX_RUN, FREQ_RARER_FACTOR_RUN)
    } else if oth_text.chars().count() <= SHORT_HOMOGRAPH_MAX {
        (SHORT_COMMON_MAX, FREQ_RARER_FACTOR)
    } else {
        (FREQ_COMMON_MAX, FREQ_RARER_FACTOR)
    };
    let Some(oth_rank) = freq_rank(oth_text, other, en_freq, he_freq) else {
        return false; // the other reading isn't even a common word — don't override.
    };
    if oth_rank > common_max {
        return false;
    }
    match freq_rank(cur_text, current, en_freq, he_freq) {
        // Current reading is also ranked: switch only if the other is many times more common.
        Some(cur_rank) => cur_rank >= oth_rank.saturating_mul(rarer_factor),
        // Current reading is absent from the top-N list while the other is very
        // common: the common reading almost certainly wins.
        None => true,
    }
}

/// Longest reading the short-word gate has an opinion about.
const SHORT_MAX: usize = 3;

/// Automatic corrections need at least two letters of actual word text.
///
/// A lone key is too ambiguous to rewrite: it may be an unfinished word, a
/// shortcut key, or one of the one-letter words that exists only in the other
/// layout. Dictionary membership alone must never turn a one-character token
/// into a character from the other layout. User-configured abbreviations remain
/// allowed because they are explicit instructions rather than an inferred
/// correction.
const MIN_AUTOMATIC_WORD_CHARS: usize = 2;

/// A short reading ranked this common is not a collision.
///
/// The top of a frequency list is where the words people actually mistype the
/// layout of live — `the`, `and`, `של`, `זה`. Two or three letters of one of
/// those is not the accidental dictionary hit the gate exists to suppress.
const SHORT_COMMON_MAX: u32 = 500;

/// Even with short switching enabled, rare dictionary hits are too ambiguous.
// Fixed corpus-rank cutoff can miss uncommon words; tune against an
// expanded accuracy corpus if short-word recall becomes a problem.
const SHORT_ENABLED_MAX: u32 = 30_000;
/// An established run in the target language supports less common short words.
const SHORT_RUN_MAX: u32 = 50_000;

/// Whether `text`, read as `lang`, is too short to be believed as a trigger.
///
/// Short readings require frequency evidence. RECAST_SHORT=0 tightens the
/// limit to very common words; enabling it still rejects rare dictionary hits.
///
/// `short_enabled` is passed rather than read from the global config so the
/// gate can be tested at all — the global is a `OnceLock` holding the shipped
/// default, and every test would otherwise exercise only the disabled path.
fn too_short_to_trigger(
    text: &str,
    lang: Language,
    short_enabled: bool,
    en_freq: Freq,
    he_freq: Freq,
) -> bool {
    if text.chars().count() > SHORT_MAX {
        return false;
    }
    let max_rank = if short_enabled {
        SHORT_ENABLED_MAX
    } else {
        SHORT_COMMON_MAX
    };
    freq_rank(text, lang, en_freq, he_freq).is_none_or(|rank| rank > max_rank)
}

fn too_short_in_run(
    text: &str,
    lang: Language,
    short_enabled: bool,
    run: Run,
    en_freq: Freq,
    he_freq: Freq,
) -> bool {
    too_short_to_trigger(text, lang, short_enabled, en_freq, he_freq)
        && (!short_enabled
            || !run.favours(lang)
            || freq_rank(text, lang, en_freq, he_freq).is_none_or(|rank| rank > SHORT_RUN_MAX))
}

/// One-letter inflectional prefixes that Hebrew attaches to nouns/verbs:
/// ו (and), ה (the), ל (to/for), ב (in), כ (as/like), מ (from), ש (that).
const HE_PREFIXES: &[char] = &['ו', 'ה', 'ל', 'ב', 'כ', 'מ', 'ש'];

/// The prefix *pairs* Hebrew actually stacks, outermost letter first.
///
/// Hebrew does not stack these freely, so this is a whitelist rather than a
/// loop: the definite article ה contracts into a preceding ב/ל/כ (ב+ה+בית is
/// written בבית, never בהבית), and ה is innermost anyway and never sits over
/// another prefix. What is genuinely written is the conjunction ו over any of
/// the others, the relativiser ש over the simple prepositions, כש, and מ over
/// ה or ש.
///
/// Longer stacks are listed separately rather than stripping prefixes freely.
const HE_PREFIX_PAIRS: &[&str] = &[
    "וה", "ול", "וב", "וכ", "ומ", "וש", "שה", "של", "שב", "שכ", "שמ", "כש", "מה", "מש",
];

/// Conjunction over a supported pair, or כש over an article/preposition.
const HE_PREFIX_TRIPLES: &[&str] = &[
    "ושה", "ושל", "ושב", "ושכ", "ושמ", "וכש", "ומה", "ומש", "כשה", "כשב", "כשל", "כשמ", "לכש",
];

/// Supported conjunction and temporal stacks with four letters.
const HE_PREFIX_QUADS: &[&str] = &["וכשה", "וכשל", "וכשב", "וכשמ", "לכשה", "ולכש"];

/// Shortest stem multiple stripped prefixes may leave behind. A single letter is not
/// a word anyone was writing — it is what is left over when the stripping was
/// wrong, and matching on it would make the guard fire on almost anything
/// starting with two of these letters.
const HE_STEM_MIN: usize = 2;

/// Inferred inflections need a stem people actually use, in either language.
// ponytail: fixed stem-rank cutoff; tune against more real typing reports.
const INFERRED_STEM_MAX_RANK: u32 = 75_000;

/// A single English apostrophe joining a productive possessive or contraction.
/// Reject other punctuation, digits, and multiple apostrophes before lookup.
pub(crate) fn english_form(text: &str) -> Option<(&str, &str)> {
    ["n't", "'s", "'ll", "'re", "'ve", "'d", "'m"]
        .iter()
        .find_map(|suffix| {
            let stem = text.strip_suffix(suffix)?;
            let enough_letters =
                stem.len() >= 2 || (stem == "i" && matches!(*suffix, "'m" | "'d" | "'ll" | "'ve"));
            (enough_letters && stem.bytes().all(|b| b.is_ascii_lowercase()))
                .then_some((stem, *suffix))
        })
}

fn english_stem(text: &str) -> Option<&str> {
    english_form(text).map(|(stem, _)| stem)
}

/// Canonical apostrophe forms need a ranked folded entry or possessive stem.
pub(crate) fn english_form_rank(text: &str, dict: Dict, freq: Freq) -> Option<u32> {
    let (stem, suffix) = english_form(text)?;
    let folded = text.replace('\'', "");
    if suffix == "'s" {
        if !dict.contains(stem) {
            return None;
        }
        freq.rank(&folded).or_else(|| freq.rank(stem))
    } else if dict.contains(&folded) || dict.contains(stem) {
        freq.rank(&folded)
    } else {
        None
    }
}

/// Hebrew lookup with a prefix fallback: if the word is not in the dict
/// directly, try stripping the inflectional prefixes off the front and looking
/// up the stem.
///
/// One prefix is stripped unconditionally; longer stacks must appear in
/// [`HE_PREFIX_PAIRS`], [`HE_PREFIX_TRIPLES`], or [`HE_PREFIX_QUADS`]. Over-matching here is the safe
/// direction — this is the *guard*
/// test, so a word it recognises is a word left alone rather than a word
/// rewritten.
fn matches_hebrew(word: &str, dict: Dict) -> bool {
    dict.contains(word) || hebrew_stem(word, dict).is_some()
}

pub(crate) fn hebrew_stem(word: &str, dict: Dict) -> Option<&str> {
    hebrew_stems(word, dict).next()
}

/// Enumerate supported boundaries without greedily committing to one stem.
/// The same prefix grammar serves guards, ranked inference, and completion.
pub(crate) fn hebrew_prefix_splits(word: &str) -> impl Iterator<Item = (&str, &str)> {
    // Every character of a supported stack is itself a prefix letter.
    // Stop at the first other letter, even when testing a spelling variant.
    word.char_indices()
        .take(4)
        .take_while(|(_, letter)| HE_PREFIXES.contains(letter))
        .enumerate()
        .filter_map(move |(index, (start, letter))| {
            let (prefix, stem) = word.split_at(start + letter.len_utf8());
            let supported = match index {
                0 => !stem.is_empty(),
                1 => HE_PREFIX_PAIRS.contains(&prefix),
                2 => HE_PREFIX_TRIPLES.contains(&prefix),
                3 => HE_PREFIX_QUADS.contains(&prefix),
                _ => false,
            };
            (supported && (index == 0 || stem.chars().count() >= HE_STEM_MIN))
                .then_some((prefix, stem))
        })
}

fn hebrew_stems(word: &str, dict: Dict) -> impl Iterator<Item = &str> {
    hebrew_prefix_splits(word)
        .map(|(_, stem)| stem)
        .filter(move |stem| dict.contains(stem))
}

/// A shallow unranked dictionary hit must not hide a stronger deeper stem.
pub(crate) fn ranked_hebrew_stem(
    word: &str,
    dict: Dict,
    freq: Freq,
    min_letters: usize,
) -> Option<(&str, u32)> {
    hebrew_stems(word, dict)
        .filter(|stem| stem.chars().count() >= min_letters)
        .filter_map(|stem| freq.rank(stem).map(|rank| (stem, rank)))
        .min_by_key(|(_, rank)| *rank)
}

/// Infer an unlisted Hebrew inflection only from a ranked dictionary stem.
/// Existing English words and common names still take precedence.
fn prefixed_hebrew_target(
    text_en: &str,
    text_he: &str,
    en_dict: Dict,
    he_dict: Dict,
    en_freq: Freq,
    he_freq: Freq,
) -> bool {
    Config::global().freq_enabled
        && text_he.chars().count() >= 5
        && !en_dict.contains(text_en)
        && en_freq
            .rank(text_en)
            .is_none_or(|rank| rank > INFERRED_STEM_MAX_RANK)
        && ranked_hebrew_stem(text_he, he_dict, he_freq, 3)
            .is_some_and(|(_, rank)| rank <= INFERRED_STEM_MAX_RANK)
}

/// Dictionary membership, including canonical English apostrophe spellings of
/// an existing folded entry. Inferred targets use [`valid_target`] separately.
fn valid_strict(text: &str, lang: Language, en_dict: Dict, he_dict: Dict) -> bool {
    if text.is_empty() {
        return false;
    }
    match lang {
        // The English word list stores contractions without apostrophes;
        // accept the canonical spelling through the same folded entry.
        Language::English => {
            en_dict.contains(text)
                || english_stem(text).is_some_and(|stem| {
                    (!text.ends_with("'s") || en_dict.contains(stem))
                        && en_dict.contains(&text.replace('\'', ""))
                })
        }
        Language::Hebrew => he_dict.contains(text),
    }
}

/// A layout target may also be a productive English apostrophe form or Hebrew
/// prefix attached to a common dictionary stem. Hebrew needs four stem letters
/// to limit accidental hits.
// ponytail: prefix heuristic cannot validate grammar; add morphological analysis
// if the accuracy corpus exposes false positives.
fn valid_target(
    text: &str,
    lang: Language,
    en: Dict,
    he: Dict,
    en_freq: Freq,
    he_freq: Freq,
) -> bool {
    valid_strict(text, lang, en, he)
        || (lang == Language::English
            && Config::global().freq_enabled
            && english_stem(text).is_some_and(|stem| {
                en.contains(stem)
                    && freq_rank(text, lang, en_freq, he_freq)
                        .is_some_and(|rank| rank <= INFERRED_STEM_MAX_RANK)
            }))
        || (lang == Language::Hebrew
            && HE_PREFIXES.iter().any(|&prefix| {
                text.strip_prefix(prefix).is_some_and(|stem| {
                    stem.chars().count() >= 4
                        && he.contains(stem)
                        && he_freq
                            .rank(stem)
                            .is_some_and(|rank| rank <= FREQ_COMMON_MAX)
                })
            }))
}

/// Looser membership for `lang`. This is the *guard* test — "the user already
/// typed a real word in this layout, leave it alone." Hebrew adds the one-letter
/// inflectional-prefix fallback so prefixed real words (absent from the dict
/// directly) still count and are never carved up. English also protects
/// possessives and contractions with dictionary stems.
fn valid_loose(text: &str, lang: Language, en_dict: Dict, he_dict: Dict) -> bool {
    if text.is_empty() {
        return false;
    }
    match lang {
        Language::English => {
            valid_strict(text, lang, en_dict, he_dict)
                || english_stem(text).is_some_and(|stem| en_dict.contains(stem))
        }
        Language::Hebrew => matches_hebrew(text, he_dict),
    }
}

/// Whole-word decision when the current layout is known. This is the core of the
/// "works like magic" behaviour: the decision is anchored on what the user is
/// *actually* typing in, instead of guessing symmetrically from the keystrokes.
///
/// `text_en` / `text_he` are the same key sequence read under each layout;
/// `current` is the live keyboard layout.
///
///   1. The keystrokes already form a strict word in the **current** layout →
///      trust the user, do nothing. This is the user's own rule from day one:
///      "to change a word it must not mean anything in the current language."
///      It also covers homographs (valid in both layouts), which are left to
///      the layout the user is actually in.
///   2. Else they form a confident word in the **other** layout →
///      the user typed in the wrong layout, switch. (Fixes the actual
///      mistypes.) Short words (≤3 chars) are collision-prone, so this trigger
///      can be turned off for them via `RECAST_SHORT=0`.
///   3. In English, an unlisted Hebrew prefix form with a ranked stem may
///      trigger a switch, unless the English reading is a common name/token.
///   4. Otherwise it's an unknown word (name/typo/slang) → leave it alone.
///
/// Note: the guard is deliberately *strict*, not loose — a looked-up word is
/// better evidence than an inferred one. But a prefixed Hebrew form whose keys
/// also spell a real English word is not thereby worthless: it used to lose
/// outright, and now it costs the English reading a frequency contest to win
/// (see `a_prefixed_hebrew_form_only_loses_to_a_common_english_word`).
#[allow(clippy::too_many_arguments)]
fn decide_known(
    text_en: &str,
    text_he: &str,
    current: Language,
    run: Run,
    en_dict: Dict,
    he_dict: Dict,
    en_freq: Freq,
    he_freq: Freq,
) -> Option<Language> {
    let other = current.other();
    let cur_text = if current == Language::English {
        text_en
    } else {
        text_he
    };
    let oth_text = if other == Language::English {
        text_en
    } else {
        text_he
    };

    // Single-character inputs are only corrected if they are real dictionary
    // words (e.g. "i", "a" in English). This prevents stray single keystrokes
    // like "r" on Hebrew layout from triggering a layout switch.
    if oth_text.chars().count() == 1 && !valid_strict(oth_text, other, en_dict, he_dict) {
        return None;
    }

    let oth_strict = valid_strict(oth_text, other, en_dict, he_dict);
    // Short words need frequency evidence for both plain switches and the
    // homograph tie-break. RECAST_SHORT=0 tightens that confidence threshold.
    let short_block = too_short_in_run(
        oth_text,
        other,
        Config::global().short_enabled,
        run,
        en_freq,
        he_freq,
    );

    // Guard: the current layout already forms a strict word (including the
    // homograph case where both layouts do) → preserve user intent, unless the
    // other reading is decisively more common (frequency tie-break).
    if valid_strict(cur_text, current, en_dict, he_dict) {
        // A trailing letter such as final pe can become punctuation in
        // English. A shorter reading is weaker evidence than a complete
        // dictionary word. Require an established run before discarding it.
        if oth_strict
            && (run.favours(other) || oth_text.chars().count() >= cur_text.chars().count())
            && !short_block
            && other_decisively_more_common(
                cur_text, current, oth_text, other, run, en_freq, he_freq,
            )
        {
            return Some(other);
        }
        return None;
    }
    if short_block {
        return None;
    }
    // Trigger: the other layout yields a confident word → switch.
    if valid_target(oth_text, other, en_dict, he_dict, en_freq, he_freq) {
        // …unless the current reading is a *loose* match — an inflected form
        // the stem rules recognise without the dictionary holding it outright.
        // That is weaker evidence than a strict hit, since it is inferred
        // rather than looked up, but it is a long way from nothing: switching
        // on top of it rewrites a real Hebrew word into an unrelated English
        // one, which is the most damaging thing this function can do. So the
        // English reading has to win a frequency contest first, and the run
        // counts towards it exactly as it does for a homograph above.
        //
        // Hebrew prefixes and English apostrophe forms both reach this guard.
        if valid_loose(cur_text, current, en_dict, he_dict)
            && !other_decisively_more_common(
                cur_text, current, oth_text, other, run, en_freq, he_freq,
            )
        {
            return None;
        }
        return Some(other);
    }
    if other == Language::Hebrew
        && prefixed_hebrew_target(text_en, text_he, en_dict, he_dict, en_freq, he_freq)
    {
        return Some(other);
    }
    None
}

/// Whole-word decision when the current layout can't be determined. Falls back
/// to a symmetric rule using dictionary words and confident inflected
/// targets, with frequency evidence resolving competing readings.
fn decide_unknown(
    text_en: &str,
    text_he: &str,
    run: Run,
    en_dict: Dict,
    he_dict: Dict,
    en_freq: Freq,
    he_freq: Freq,
) -> Option<Language> {
    // Single-character inputs are only corrected if they are real dictionary
    // words (e.g. "i", "a" in English). This prevents stray single keystrokes
    // from triggering a layout switch when the layout is unknown.
    if text_en.chars().count() == 1 && !valid_strict(text_en, Language::English, en_dict, he_dict) {
        return None;
    }
    if text_he.chars().count() == 1 && !valid_strict(text_he, Language::Hebrew, en_dict, he_dict) {
        return None;
    }

    // Short-word gate: when disabled, a short uncommon reading never counts as a
    // trigger — the same collision guard as in `decide_known`.
    let enabled = Config::global().short_enabled;
    let short_ok = |text: &str, lang| !too_short_in_run(text, lang, enabled, run, en_freq, he_freq);
    let en_target = short_ok(text_en, Language::English)
        && valid_target(
            text_en,
            Language::English,
            en_dict,
            he_dict,
            en_freq,
            he_freq,
        );
    let he_target = short_ok(text_he, Language::Hebrew)
        && valid_target(
            text_he,
            Language::Hebrew,
            en_dict,
            he_dict,
            en_freq,
            he_freq,
        );
    // If exactly one layout has a confident target, switch to that layout.
    if en_target && !he_target {
        return Some(Language::English);
    } else if he_target && !en_target {
        return Some(Language::Hebrew);
    } else if en_target && he_target {
        // Both layouts read as words: break the tie by frequency (and by the
        // run, which is usually the stronger of the two), else leave it alone.
        // The winner must be decisively more common than the loser.
        if other_decisively_more_common(
            text_he,
            Language::Hebrew,
            text_en,
            Language::English,
            run,
            en_freq,
            he_freq,
        ) {
            return Some(Language::English);
        } else if other_decisively_more_common(
            text_en,
            Language::English,
            text_he,
            Language::Hebrew,
            run,
            en_freq,
            he_freq,
        ) {
            return Some(Language::Hebrew);
        }
    }
    None
}

/// Common prose words where a second initial capital is usually a late Shift release.
const DOUBLE_INITIAL_WORDS: &[&str] = &[
    "because", "could", "hello", "please", "should", "sorry", "thank", "thanks", "that", "the",
    "their", "there", "these", "they", "this", "those", "what", "when", "where", "which", "while",
    "would",
];

/// The capitalization the user typed, recovered from the shift/caps-lock state
/// of each key. The word buffers hold key *positions*, which say nothing about
/// case on their own, so this is tracked alongside them and re-applied to
/// whatever the pipelines decide to type back — otherwise correcting `Helo`
/// would quietly hand back a lowercase `hello`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// No shift anywhere.
    Lower,
    /// First letter shifted, the rest not: a sentence opener or a name.
    Title,
    /// Shift stayed down for the second letter of an otherwise lowercase word.
    DoubleInitial,
    /// Every letter shifted: an acronym, or someone shouting.
    Upper,
    /// Irregular capitalization, such as a camelCase identifier.
    Mixed,
}

impl Case {
    /// The case pattern of a word whose letters were typed with these shift
    /// states.
    fn of(shifted: &[bool]) -> Case {
        match shifted.split_first() {
            None => Case::Lower,
            Some((false, rest)) if rest.iter().all(|&s| !s) => Case::Lower,
            // A single shifted letter reads as a capital, not as an acronym.
            Some((true, [])) => Case::Title,
            Some((true, rest)) if rest.iter().all(|&s| s) => Case::Upper,
            Some((true, rest)) if rest.iter().all(|&s| !s) => Case::Title,
            Some((true, [true, tail @ ..])) if tail.iter().all(|&s| !s) => Case::DoubleInitial,
            // Anything else (sHiFtY) is not a pattern worth reproducing.
            Some(_) => Case::Mixed,
        }
    }

    /// Re-apply the pattern to a replacement word. Only ASCII letters are
    /// touched, so a Hebrew reading (which has no case) passes through
    /// unchanged, as does an expansion's punctuation.
    fn apply(self, text: &str) -> String {
        match self {
            Case::Lower | Case::Mixed => text.to_string(),
            Case::Upper => text.to_ascii_uppercase(),
            Case::Title | Case::DoubleInitial => {
                let mut out = text.to_owned();
                if let Some(index) = out
                    .find(char::is_alphabetic)
                    .filter(|&index| out.as_bytes()[index].is_ascii_alphabetic())
                {
                    out[index..index + 1].make_ascii_uppercase();
                }
                out
            }
        }
    }
}

/// What the correction pipelines decided to do with a finished word.
///
/// A correction may be produced by one pipeline or by a composition of them
/// (see [`plan`]). In particular, a misspelled English word typed while the
/// Hebrew layout is active needs both a layout switch and a spelling rewrite.
#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    /// Wrong-layout mistype: the layout has already been switched, so the
    /// caller should erase `keys[start..]` and put the corrected word in its
    /// place. `start = 0` is the whole buffer; a non-zero `start` comes from
    /// the missing-space split.
    ///
    /// `text` is the finished word, including its planned capitalization and
    /// punctuation. Keycode injectors encode that text under the target `lang`.
    Layout {
        start: usize,
        text: String,
        lang: Language,
    },
    /// The same keystrokes are a plausible misspelling under the other
    /// layout. The layout has already been switched to `lang`; unlike a plain
    /// layout fix, callers must type `text` rather than replaying the original
    /// keys because those keys still spell the uncorrected word.
    LayoutSpelling { text: String, lang: Language },
    /// Rewrite in the current layout, from either speller or an English
    /// abbreviation expansion. The layout is untouched; `lang` selects the
    /// keymap for injection, history, and undo.
    Spelling { text: String, lang: Language },
    /// Replace an entire merged token with its corrected final word.
    /// `previous_layout` is set only when the layout was switched.
    Suffix {
        text: String,
        lang: Language,
        previous_layout: Option<Language>,
        kind: FixKind,
    },
}

/// Everything a finished word produced: what to do about it, and what language
/// it turned out to be.
///
/// The second half is not for this word — it is for the next one. The listener
/// feeds it into [`History`], and the run that comes back out is what lets a
/// genuinely ambiguous key sequence be resolved by what was being written around
/// it rather than by frequency tables alone.
pub struct Outcome {
    /// The selected planner operation, also shown by the offline preview.
    pub reason: &'static str,
    /// Evidence captured by this decision, without replaying it after settings change.
    pub details: String,
    /// Stable aggregate statistics tag, only for an applied correction.
    pub rule: Option<&'static str>,
    /// Why automatic correction stayed silent, when it nearly did not.
    /// Tags and margins only; never the typed text.
    pub abstain: Option<Abstain>,
    /// The correction to apply, or `None` to leave the word alone.
    pub fix: Option<Fix>,
    /// The language the word turned out to be, when that is knowable at all.
    pub lang: Option<Language>,
}

/// The language a key sequence is in, when the dictionaries agree on an answer.
///
/// `None` for a sequence that reads as a word in both layouts (which says
/// nothing) and for one that reads as a word in neither (a name, a handle, a
/// typo — also nothing). Only an unambiguous reading is evidence, and evidence
/// is all the run is allowed to be built from.
fn observed(word_en: &str, word_he: &str, en_dict: Dict, he_dict: Dict) -> Option<Language> {
    let en = valid_loose(word_en, Language::English, en_dict, he_dict);
    let he = valid_loose(word_he, Language::Hebrew, en_dict, he_dict);
    match (en, he) {
        (true, false) => Some(Language::English),
        (false, true) => Some(Language::Hebrew),
        _ => None,
    }
}

/// One key sequence read under one layout, split at the word's end.
///
/// A finished word is rarely just letters: people end clauses with `,` and
/// sentences with `.`, and those characters are in the buffer like any other.
/// Asking the dictionary about `hello,` gets a miss, which is why a mistyped
/// word used to go uncorrected precisely where words most often end — and why a
/// spelling fix, retyped from the word alone, used to swallow the comma with
/// it. So the trailing punctuation is set aside once, here: [`word`](Self::word)
/// is what the dictionaries are asked about, [`tail`](Self::tail) is what has to
/// be put back after whatever they answer, and `full` is the two together — the
/// characters actually on screen, one per key.
///
/// Only the *trailing* run is separated. Punctuation inside a word is part of it
/// (`don't`), and a leading `(` is left in place because both readings have to
/// keep agreeing character-for-character with the keys, which is what lets a
/// correction be erased and put back by count.
#[derive(Clone, Copy)]
struct Reading<'a> {
    /// Everything the keys spell in this layout.
    full: &'a str,
    /// The word: `full` up to the trailing punctuation.
    word: &'a str,
    /// The trailing punctuation, `""` when the word ends the buffer.
    tail: &'a str,
}

/// Whether a character the keys produced belongs to the word itself, rather
/// than to the punctuation trailing it.
///
/// `trusted_shift` says whether the map that produced `c` knows about shift.
/// The English map does, so `!` arrives as `!` and can be set aside. Hebrew
/// callbacks may supply either mapped shifted symbols or unshifted readings.
/// Trust supported shifted punctuation when it is supplied explicitly; keep
/// other shifted readings in the word because their visible character is
/// unknown. This preserves the conservative handling of shifted letter keys
/// and callbacks that still return `1` for Shift+1 or `.` for Shift+Slash.
fn in_word(c: char, shift: bool, trusted_shift: bool) -> bool {
    c.is_alphanumeric() || (shift && !trusted_shift && !"~!@#$%^&*()_+{}|:\"<>?".contains(c))
}

impl<'a> Reading<'a> {
    /// `word_end` is the byte offset the caller recorded while folding: the end
    /// of the last character that counts as part of the word.
    fn new(full: &'a str, word_end: usize) -> Self {
        Self {
            full,
            word: &full[..word_end],
            tail: &full[word_end..],
        }
    }

    #[cfg(test)]
    fn of(full: &'a str) -> Self {
        Self::new(full, full.len())
    }
}

/// Internal counterpart of [`Fix`] that still carries the target language, so
/// the pure planner can be tested without performing the switch.
#[derive(Clone, Debug, PartialEq)]
enum Plan {
    Switch {
        lang: Language,
        start: usize,
    },
    Spell {
        text: String,
    },
    SwitchAndSpell {
        lang: Language,
        text: String,
    },
    HebrewSpell {
        text: String,
    },
    /// An exact phrase on the current or alternate keyboard.
    Space {
        lang: Language,
        phrase: &'static str,
    },
    /// A user-configured abbreviation was typed out in full.
    Expand {
        text: String,
    },
}

#[derive(Clone)]
struct Proposal {
    plan: Plan,
    lead: f32,
    /// Spelling margins already compare context-adjusted alternatives.
    context_scored: bool,
}

struct SpellingDecision {
    proposal: Option<Proposal>,
    abstain: Option<Abstain>,
}

impl SpellingDecision {
    fn accepted(proposal: Proposal) -> Self {
        Self {
            proposal: Some(proposal),
            abstain: None,
        }
    }

    fn silent(abstain: Option<Abstain>) -> Self {
        Self {
            proposal: None,
            abstain,
        }
    }
}

/// What a spelling fix or an expansion puts on screen: the new word in the case
/// the old one was typed in, followed by the punctuation that ended it.
///
/// The caller erases every character the user typed, the punctuation included —
/// it sits between the cursor and the word, so there is no erasing around it —
/// which means anything left out here is deleted from the user's text. That is
/// what used to happen to the comma in `recieve,`.
fn respelled(fixed: &str, case: Case, tail: &str) -> String {
    let mut out = case.apply(fixed);
    out.push_str(tail);
    out
}

/// Preserve sentence punctuation only where both layouts treat those keys as
/// punctuation. A key that completes a word in either layout keeps its reading.
fn preserve_layout_punctuation(text: &mut String, source: Reading, target: Reading) {
    let shared = target
        .tail
        .char_indices()
        .rev()
        .zip(source.tail.char_indices().rev())
        .take_while(|(_, (_, source))| {
            matches!(
                source,
                '.' | ',' | '!' | '?' | ':' | ';' | ')' | ']' | '}' | '"' | '\''
            )
        })
        .last();
    if let Some(((target_start, _), (source_start, _))) = shared {
        let mapped_len = target.tail.len() - target_start;
        text.truncate(text.len() - mapped_len);
        text.push_str(&source.tail[source_start..]);
    }
}

/// Whether a learned replacement is English text (ignoring spaces and
/// punctuation). This lets a remembered composed correction keep switching to
/// English on later occurrences instead of replaying English letters through
/// the still-active Hebrew layout.
fn is_english_text(text: &str) -> bool {
    let mut letters = text.chars().filter(|c| c.is_alphabetic());
    letters.next().is_some_and(|first| {
        first.is_ascii_alphabetic() && letters.all(|c| c.is_ascii_alphabetic())
    })
}

#[derive(Clone)]
struct PlanningResult {
    plan: Option<Plan>,
    abstain: Option<Abstain>,
    keep_reason: Option<&'static str>,
}

impl PlanningResult {
    fn accepted(plan: Plan) -> Self {
        Self {
            plan: Some(plan),
            abstain: None,
            keep_reason: None,
        }
    }

    fn silent(abstain: Option<Abstain>) -> Self {
        Self {
            plan: None,
            abstain,
            keep_reason: None,
        }
    }

    /// The original must stay intact, even if a suffix can be corrected.
    fn kept(reason: &'static str) -> Self {
        Self {
            keep_reason: Some(reason),
            ..Self::silent(None)
        }
    }
}

/// Pure planning step: decide what to do with the word, given the folded
/// buffers, the per-key offset tables, and the live `current` layout. Kept free
/// of any I/O so it is unit testable; the actual layout switch happens in the
/// caller.
///
/// Explicit abbreviation rules in either language precede inference. An accepted exact or
/// typo-tolerant alternate-layout match takes priority over contextual ranking.
/// Other spelling and learned proposals compete with leaving the literal token
/// alone. Layout eligibility checks the whole buffer before the suffix fallback;
/// spelling evaluates both languages and preserves recognized words and forms.
/// A confident layout and spelling repair may compose into one atomic plan.
/// Context adjusts eligible evidence without widening its hard search gates.
#[allow(clippy::too_many_arguments)]
fn plan(
    en: Reading,
    he: Reading,
    offsets_en: &[usize],
    offsets_he: &[usize],
    current: Option<Language>,
    run: Run,
    case: Case,
    en_dict: Dict,
    he_dict: Dict,
    en_freq: Freq,
    he_freq: Freq,
    layout_only: bool,
    context: Option<&crate::complete::PhraseContext>,
    details: &mut String,
    suffix_allowed: &mut bool,
) -> PlanningResult {
    let preference = Config::global().language_preference;
    details.push_str(&format!("\nLanguage preference: {}.", preference.label()));
    // A lowercase letter followed by the comma key can be a complete
    // two-letter Hebrew word (t, spells את). Compare both physical keys only
    // for common exact matches. Preserve initials and standalone English words.
    let en = if current == Some(Language::English)
        && case == Case::Lower
        && matches!(en.word.as_bytes(), [b'b'..=b'h' | b'j'..=b'z'])
        && en.tail.starts_with(',')
        && he.word.ends_with('ת')
        && he.word.chars().count() == 2
        && he_dict.contains(he.word)
        && he_freq
            .rank(he.word)
            .is_some_and(|rank| rank <= SHORT_COMMON_MAX)
        && !crate::complete::suppressed(en.word)
        && (layout_only || crate::complete::longest_abbreviation(en.full, en.word.len()).is_none())
    {
        Reading::new(en.full, en.word.len() + 1)
    } else {
        en
    };
    let candidate = plan_candidate(
        en,
        he,
        current,
        run,
        case,
        en_dict,
        he_dict,
        en_freq,
        he_freq,
        layout_only,
        context,
        details,
    );
    let Some(candidate) = candidate.plan else {
        if candidate.keep_reason.is_some()
            || candidate
                .abstain
                .is_some_and(|a| matches!(a.tag, "possible_hebrew_name" | "possible_name"))
        {
            *suffix_allowed = false;
        }
        return candidate;
    };
    // A rejected whole-word proposal must not be retried as a partial word.
    *suffix_allowed = false;
    // One final gate covers exact, split, learned, and combined spelling switches.
    // Explicit expansions and spelling within the current layout pass unchanged.
    if preference_allows_plan(
        &candidate, preference, en, he, offsets_en, offsets_he, current, run, en_dict, he_dict,
        en_freq, he_freq, details,
    ) {
        PlanningResult::accepted(candidate)
    } else {
        PlanningResult {
            abstain: Some(Abstain {
                tag: "preference_rejected",
                lead: None,
            }),
            ..PlanningResult::kept("Layout preserved by language preference")
        }
    }
}

fn preference_rank_limit(len: usize, established: bool) -> u32 {
    if len <= SHORT_MAX {
        if established {
            FREQ_COMMON_MAX
        } else {
            SHORT_COMMON_MAX
        }
    } else if established {
        FREQ_COMMON_MAX_RUN
    } else {
        FREQ_COMMON_MAX
    }
}

/// A preference is an additional precision gate, never permission to bypass the
/// balanced planner's protections. Existing thresholds supply the stricter bars:
/// top-500 short words, top-5,000 longer words, and top-20,000 with a confirmed run.
#[allow(clippy::too_many_arguments)]
fn preference_allows_plan(
    candidate: &Plan,
    preference: LanguagePreference,
    en: Reading,
    he: Reading,
    offsets_en: &[usize],
    offsets_he: &[usize],
    current: Option<Language>,
    run: Run,
    en_dict: Dict,
    he_dict: Dict,
    en_freq: Freq,
    he_freq: Freq,
    details: &mut String,
) -> bool {
    let (lang, start, repaired) = match candidate {
        Plan::Switch { lang, start } => (*lang, *start, None),
        Plan::SwitchAndSpell { lang, text } => (*lang, 0, Some(text.as_str())),
        Plan::Space { lang, phrase } => (*lang, 0, Some(*phrase)),
        _ => return true,
    };
    if !preference.disfavours(lang) || current == Some(lang) {
        return true;
    }
    let (source, target, offsets_source, offsets_target) = match lang {
        Language::English => (he.word, en.word, offsets_he, offsets_en),
        Language::Hebrew => (en.word, he.word, offsets_en, offsets_he),
    };
    let (source, target) = if start == 0 {
        (source, target)
    } else {
        (
            &source[offsets_source[start]..],
            &target[offsets_target[start]..],
        )
    };
    let target = repaired.unwrap_or(target);
    let established = run.favours(lang);
    if let Plan::Space { phrase, .. } = candidate {
        // A common component cannot lend its rank to a rarer neighbor.
        for part in phrase.split(' ') {
            let limit = preference_rank_limit(part.chars().count(), established);
            let rank = freq_rank(part, lang, en_freq, he_freq);
            details.push_str(&format!(
                "\n{part:?} has frequency rank {}. Switching to {lang:?} requires rank <= {limit}.",
                rank.map_or_else(|| "unranked".into(), |rank| rank.to_string())
            ));
            if rank.is_none_or(|rank| rank > limit) {
                details.push_str("\nLayout preserved by language preference.");
                return false;
            }
        }
        details.push_str("\nEvery word passed the language preference checks.");
        return true;
    }
    let rank = freq_rank(target, lang, en_freq, he_freq).or_else(|| {
        (lang == Language::Hebrew)
            .then(|| ranked_hebrew_stem(target, he_dict, he_freq, 3))
            .flatten()
            .map(|(_, rank)| rank)
    });
    let len = target.chars().count();
    // A recent run relaxes, but never removes, the frequency gate. Combined
    // spelling repairs also need at least five letters, checked below.
    let max_rank = preference_rank_limit(len, established);
    let rejection = if valid_loose(source, lang.other(), en_dict, he_dict) && !established {
        Some("the preferred-language reading is already a recognized word or form")
    } else if repaired.is_some() && len < 5 {
        Some("a combined layout and spelling change needs at least five target letters")
    } else if rank.is_none_or(|rank| rank > max_rank) {
        Some("the alternate reading lacks sufficiently strong frequency evidence")
    } else {
        None
    };
    details.push_str(&format!(
        "\n{}: switching to {lang:?} requires frequency rank <= {max_rank}; target {target:?} rank {}; confirmed target-language run: {established}.",
        preference.label(),
        rank.map_or_else(|| "unranked".into(), |rank| rank.to_string()),
    ));
    if let Some(reason) = rejection {
        details.push_str(&format!(
            "\nLayout preserved by language preference: {reason}."
        ));
        false
    } else {
        details.push_str("\nThe switch also passed the language preference checks.");
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_candidate(
    en: Reading,
    he: Reading,
    current: Option<Language>,
    run: Run,
    case: Case,
    en_dict: Dict,
    he_dict: Dict,
    en_freq: Freq,
    he_freq: Freq,
    layout_only: bool,
    context: Option<&crate::complete::PhraseContext>,
    details: &mut String,
) -> PlanningResult {
    // Every pipeline below asks about the *word* — the punctuation the user
    // finished it with is set aside by `Reading` and put back by the caller.
    let (word_en, word_he) = (en.word, he.word);
    // A word the user has already taken back with the undo gesture is not
    // offered a second opinion. This is checked before everything else,
    // expansions included: the reading being suppressed is the one the user
    // saw, chose to keep, and would otherwise have to fight for again on every
    // repetition (see `complete::suppressed`).
    let typed = match current {
        Some(Language::Hebrew) => word_he,
        _ => word_en,
    };
    let visible = if current == Some(Language::Hebrew) {
        he
    } else {
        en
    };
    if crate::complete::suppressed(typed) || crate::complete::suppressed(visible.full) {
        details.push_str("\nProtected by an undo exception for this session.");
        return PlanningResult::silent(None);
    }

    // An expansion the user configured by hand outranks everything we infer.
    if current.is_some() && !layout_only {
        let reading = if current == Some(Language::Hebrew) {
            he
        } else {
            en
        };
        // Longest configured key wins; only unconsumed sentence punctuation remains.
        if let Some((end, expansion)) =
            crate::complete::longest_abbreviation(reading.full, reading.word.len())
        {
            details.push_str("\nApplied the configured abbreviation before inferred corrections.");
            return PlanningResult::accepted(Plan::Expand {
                text: format!("{expansion}{}", &reading.full[end..]),
            });
        }
    }
    let protects_english_spelling =
        current == Some(Language::English) && matches!(case, Case::Upper | Case::Mixed);
    if current == Some(Language::English) {
        // In English these reviewed transpositions beat accidental Hebrew words.
        // The same keys in Hebrew retain the valid Hebrew reading.
        if crate::spell::is_reviewed_short_transposition(word_en) {
            if layout_only
                || protects_english_spelling
                || crate::complete::ignored(word_en)
                || crate::complete::learned(word_en)
            {
                details.push_str("\nThe curated transposition is protected by the application mode, capitalization, or a saved word rule.");
                return PlanningResult::silent(None);
            }
            let assessment = crate::spell::assess(word_en, en_dict, en_freq, context);
            details.push_str(&format!("\n{}", assessment.details));
            return match assessment.correction {
                Some(text) => PlanningResult::accepted(Plan::Spell { text }),
                None => PlanningResult::silent(assessment.abstain),
            };
        }
    }

    // Do not infer a layout or spelling correction from a single typed letter.
    // Check the word portions, rather than `keys_len`, so trailing punctuation
    // cannot make a one-letter word look long enough.
    if word_en.chars().count() < MIN_AUTOMATIC_WORD_CHARS
        || word_he.chars().count() < MIN_AUTOMATIC_WORD_CHARS
    {
        details.push_str("\nSingle-letter words are not corrected automatically.");
        return PlanningResult::silent(None);
    }

    // Whole-buffer decision first — this is what fires for virtually every real
    // correction.
    let whole = match current {
        Some(cur) => decide_known(
            word_en, word_he, cur, run, en_dict, he_dict, en_freq, he_freq,
        ),
        None => decide_unknown(word_en, word_he, run, en_dict, he_dict, en_freq, he_freq),
    };
    if let Some(current) = current {
        let (typed, alternate) = if current == Language::English {
            (word_en, word_he)
        } else {
            (word_he, word_en)
        };
        let current_word = valid_strict(typed, current, en_dict, he_dict);
        if current_word {
            details.push_str(if whole.is_some() {
                "\nBoth readings are words; the alternate won the decisive frequency and language-history comparison."
            } else {
                "\nLayout preserved: the current reading is a dictionary word; the alternate did not win the decisive frequency and language-history comparison."
            });
        } else if whole.is_none()
            && too_short_in_run(
                alternate,
                current.other(),
                Config::global().short_enabled,
                run,
                en_freq,
                he_freq,
            )
        {
            details.push_str(
                "\nLayout preserved: the alternate reading failed the short-word frequency gate.",
            );
        } else if whole.is_none() && valid_loose(typed, current, en_dict, he_dict) {
            details.push_str("\nLayout preserved: the current reading is a recognized form; no alternate reading overcame its protection.");
        }
    }
    let prose_tail = en.tail.bytes().all(|c| b".,!?:;)]}\"'".contains(&c));
    if let Some(lang) = current.filter(|_| whole.is_none()) {
        let english = spacing::Input {
            reading: en,
            lang: Language::English,
            dict: en_dict,
            freq: en_freq,
        };
        let hebrew = spacing::Input {
            reading: he,
            lang: Language::Hebrew,
            dict: he_dict,
            freq: he_freq,
        };
        let (source, other) = match lang {
            Language::English => (english, hebrew),
            Language::Hebrew => (hebrew, english),
        };
        if let Some(decision) = spacing::plan(source, other, case, layout_only, details) {
            return decision;
        }
    }
    // Restrict case-only rewrites to ordinary prose. The same Shift pattern
    // occurs intentionally in names such as IPv6 and identifiers such as DBus.
    if case == Case::DoubleInitial
        && current == Some(Language::English)
        && whole.is_none()
        && !layout_only
        && DOUBLE_INITIAL_WORDS.contains(&word_en)
        && prose_tail
    {
        let config = Config::global();
        let min_len = if config.spell_min_len == crate::config::DEFAULT_SPELL_MIN_LEN {
            config.spell_min_len.min(3)
        } else {
            config.spell_min_len
        };
        if config.automatic_spelling_enabled()
            && word_en.len() >= min_len
            && en_dict.contains(word_en)
            && en_freq
                .rank(word_en)
                .is_some_and(|rank| rank <= config.spell_max_rank)
            && !crate::complete::ignored(word_en)
            && !crate::complete::learned(word_en)
        {
            details.push_str("\nRepaired two initial capitals on a common English word.");
            return PlanningResult::accepted(Plan::Spell {
                text: word_en.to_owned(),
            });
        }
    }
    // Establish layout matches before the joint intent comparison. Once exact
    // matching succeeds, context must not suppress it or change its spelling
    // repair. The speller likewise checks context-free alternate repairs first.
    let spelling_decision = if layout_only {
        None
    } else {
        Some(plan_spelling(
            en,
            he,
            current,
            whole,
            case,
            en_dict,
            he_dict,
            en_freq,
            he_freq,
            if whole.is_some() { None } else { context },
            details,
        ))
    };
    let spelling_abstain = spelling_decision.as_ref().and_then(|d| d.abstain);
    let spelling = spelling_decision.and_then(|d| d.proposal);
    if let Some(lang) = whole {
        details.push_str(
            "\nAccepted exact alternate-layout match takes precedence over contextual intent.",
        );
        return PlanningResult::accepted(match spelling {
            Some(Proposal {
                plan:
                    Plan::SwitchAndSpell {
                        lang: repaired,
                        text,
                    },
                ..
            }) if repaired == lang => Plan::SwitchAndSpell { lang, text },
            _ => Plan::Switch { lang, start: 0 },
        });
    }
    if let Some(Proposal {
        plan: Plan::SwitchAndSpell { .. },
        ..
    }) = &spelling
    {
        details.push_str(
            "\nAccepted alternate-layout typo repair takes precedence over contextual intent.",
        );
        return spelling
            .map(|proposal| PlanningResult::accepted(proposal.plan))
            .unwrap_or_else(|| PlanningResult::silent(None));
    }

    // Retained pairs supply another hypothesis, never an unconditional return.
    // They must compete with the literal token and same-layout spelling.
    let learned =
        (!layout_only && !crate::complete::ignored(typed) && !crate::complete::learned(typed))
            .then(|| crate::personal::personal_candidate(typed))
            .flatten()
            .and_then(|(correction, lead)| {
                let config = Config::global();
                // Older versions learned configured expansions as spelling pairs.
                if !config.complete_enabled
                    && crate::complete::configured_abbreviation(visible.full, visible.word.len())
                        .is_some_and(|(_, expansion)| {
                            crate::personal::correction_word(&expansion) == correction
                        })
                {
                    return None;
                }
                let spelling_disabled = !config.automatic_spelling_enabled();
                let plan = learned_plan(&correction, word_en, word_he, current, spelling_disabled)?;
                if protects_english_spelling && matches!(plan, Plan::Spell { .. }) {
                    return None;
                }
                Some(Proposal {
                    plan,
                    lead,
                    context_scored: false,
                })
            });
    // These policy margins compare proposals that passed their own hard gates.
    // Context cannot manufacture an otherwise ineligible edit or layout switch.
    let mut candidates = Vec::with_capacity(4);
    if let Some(learned) = learned {
        details.push_str("\nAdded a candidate from repeatedly retained corrections; it must pass the joint intent comparison.");
        candidates.push(learned);
    }
    if let Some(spelling) = spelling {
        candidates.push(spelling);
    }
    select_plan(
        candidates,
        en,
        he,
        current,
        context,
        details,
        spelling_abstain,
    )
}

/// Rank inferred actions together with leaving the visible token alone.
/// Equivalent visible actions are one hypothesis, even when two pipelines
/// proposed them; duplicated evidence must not create artificial ambiguity.
fn select_plan(
    candidates: Vec<Proposal>,
    en: Reading,
    he: Reading,
    current: Option<Language>,
    context: Option<&crate::complete::PhraseContext>,
    details: &mut String,
    abstain: Option<Abstain>,
) -> PlanningResult {
    let typed = if current == Some(Language::Hebrew) {
        he.word
    } else {
        en.word
    };
    let context = current.and(context);
    let discount = |text: &str| context.map_or(0.0, |context| context.automatic_discount(text));
    let mut distinct: Vec<(Proposal, String, Option<Language>, f32)> = Vec::new();
    for proposal in candidates {
        let (text, language) = match &proposal.plan {
            Plan::Switch { lang, start: 0 } => (
                if *lang == Language::English {
                    en.word
                } else {
                    he.word
                }
                .to_owned(),
                Some(*lang),
            ),
            Plan::Spell { text } => (text.clone(), Some(Language::English)),
            Plan::HebrewSpell { text } => (text.clone(), Some(Language::Hebrew)),
            Plan::SwitchAndSpell { lang, text } => (text.clone(), Some(*lang)),
            // Split offsets refer to physical keys, not UTF-8 bytes. Leave
            // their validated representation intact rather than guessing text.
            Plan::Switch { .. } => ("validated missing-space split".into(), None),
            Plan::Space { .. } | Plan::Expand { .. } => {
                unreachable!("exact phrases and expansions precede inference")
            }
        };
        let score = -proposal.lead
            + if proposal.context_scored || language.is_none() {
                0.0
            } else {
                discount(typed) - discount(&text)
            };
        if let Some(existing) = distinct
            .iter_mut()
            .find(|(_, other, lang, _)| *other == text && *lang == language)
        {
            if score < existing.3 {
                *existing = (proposal, text, language, score);
            }
        } else {
            distinct.push((proposal, text, language, score));
        }
    }
    if distinct.is_empty() {
        // Internal inconsistency or no candidate evaluated: the language-specific
        // assessment already carries evidence when there is any.
        return PlanningResult::silent(abstain);
    }
    let mut scores = vec![0.0];
    details.push_str(
        "\nIntent candidates (policy costs, not confidence percentages): keep original: 0.00.",
    );
    for (_, text, language, score) in &distinct {
        details.push_str(&format!("\n  {text:?} ({language:?}): {score:.2}."));
        scores.push(*score);
    }
    let required_lead = crate::intent::threshold("joint", 4.0);
    match crate::intent::select(&scores, required_lead) {
        Some(index) if index > 0 => {
            details.push_str(&format!("\nSelected the joint intent winner with a lead of at least {required_lead:.2} over keeping the original and every competing action."));
            PlanningResult::accepted(distinct.swap_remove(index - 1).0.plan)
        }
        _ => {
            details.push_str("\nIntent remains ambiguous; preserved the original token.");
            PlanningResult::silent(Some(Abstain {
                tag: "joint_intent_ambiguous",
                lead: Some(crate::intent::normalized_lead(&scores, 0, 4.0)),
            }))
        }
    }
}

/// Route learned pairs through the correct layout and injection path. Exact
/// alternate readings need no spelling search when automatic spelling is off.
fn learned_plan(
    correction: &str,
    word_en: &str,
    word_he: &str,
    current: Option<Language>,
    spelling_disabled: bool,
) -> Option<Plan> {
    let current = current?;
    let alternate = if current == Language::English {
        word_he
    } else {
        word_en
    };
    if correction == alternate {
        return Some(Plan::Switch {
            lang: current.other(),
            start: 0,
        });
    }
    if spelling_disabled {
        return None;
    }
    if is_english_text(correction) {
        return Some(compose_spelling(
            current,
            Language::English,
            correction.to_owned(),
        ));
    }
    if correction.chars().all(|c| ('א'..='ת').contains(&c)) {
        return Some(compose_spelling(
            current,
            Language::Hebrew,
            correction.to_owned(),
        ));
    }
    None
}

/// A repeated near-identical retype of an unrecognized word can teach a repair.
/// Treat each observation as a passive vote because Backspace can also revise prose.
pub(crate) fn learn_retyped_spelling(
    from: &str,
    to: &str,
    layout: Language,
    en_dict: Dict,
    he_dict: Dict,
) {
    let config = Config::global();
    let source_len = from.chars().count();
    if !config.personal_enabled
        || !config.automatic_spelling_enabled()
        || source_len < config.spell_min_len.max(4)
        || to.chars().count() < 4
        || from == to
        || valid_loose(from, layout, en_dict, he_dict)
        || freq_rank(from, layout, en_freq(), he_freq()).is_some()
        || crate::complete::suppressed(from)
        || crate::complete::ignored(from)
        || crate::complete::learned(from)
        || !valid_strict(to, layout, en_dict, he_dict)
        || freq_rank(to, layout, en_freq(), he_freq())
            .is_none_or(|rank| rank > config.spell_max_rank)
    {
        return;
    }
    let a: Vec<_> = from.chars().collect();
    let b: Vec<_> = to.chars().collect();
    // Two independent slips are plausible in a longer word. The existing
    // repeated-observation requirement still applies before a pair is used.
    let edits = if a.len().min(b.len()) >= 7 {
        config.spell_max_dist.min(2)
    } else {
        1
    };
    if within_retype_edits(&a, &b, edits) {
        crate::personal::record_confusion(from, to);
    }
}

fn within_retype_edits(typed: &[char], target: &[char], remaining: u8) -> bool {
    let prefix = typed.iter().zip(target).take_while(|(a, b)| a == b).count();
    let (a, b) = (&typed[prefix..], &target[prefix..]);
    if a.is_empty() || b.is_empty() {
        return a.len().max(b.len()) <= usize::from(remaining);
    }
    if remaining == 0 || a.len().abs_diff(b.len()) > usize::from(remaining) {
        return false;
    }
    let next = remaining - 1;
    within_retype_edits(&a[1..], &b[1..], next)
        || within_retype_edits(&a[1..], b, next)
        || within_retype_edits(a, &b[1..], next)
        || (a.get(1) == Some(&b[0])
            && b.get(1) == Some(&a[0])
            && within_retype_edits(&a[2..], &b[2..], next))
}

#[test]
fn retyped_words_can_contain_two_independent_slips() {
    for (source, target, edits) in [
        ("keybaordd", "keyboard", 2),
        ("langauges", "language", 2),
        ("abc", "abcd", 1),
        ("אבגד", "אגבד", 1),
        ("something", "somewhere", 4),
    ] {
        let source: Vec<_> = source.chars().collect();
        let target: Vec<_> = target.chars().collect();
        assert!(!within_retype_edits(&source, &target, edits - 1));
        assert!(within_retype_edits(&source, &target, edits));
    }
}

/// A single comma can supply the final tav. Repeated punctuation is ambiguous.
fn final_tav(en: Reading, he: Reading) -> bool {
    en.tail.starts_with(',')
        && !en.tail.starts_with(",,")
        && he.word.ends_with('ת')
        && he.word.chars().count() == en.word.chars().count() + 1
}

/// A short title-cased word with two separated vowels may be a Hebrew
/// name written in Latin letters. Require an actual Hebrew dictionary hit
/// before protecting it. The transcription is evidence only, never output.
fn possible_hebrew_name(word: &str, dict: Dict) -> bool {
    // Treat initial sh as one consonant.
    let shin = word.starts_with("sh");
    let bytes = &word.as_bytes()[usize::from(shin)..];
    let consonant = |letter, last| {
        Some(match letter {
            b'f' => 'פ',
            b'b' | b'v' => 'ב',
            b'd' => 'ד',
            b'g' => 'ג',
            b'h' => 'ה',
            b'k' => 'ק',
            b'l' => 'ל',
            b'm' if last => 'ם',
            b'm' => 'מ',
            b'n' if last => 'ן',
            b'n' => 'נ',
            b'r' => 'ר',
            b's' => 'ס',
            b't' => 'ת',
            b'y' => 'י',
            b'z' => 'ז',
            _ => return None,
        })
    };
    // In short names a vowel can stand for alef or ayin, a doubled
    // consonant can represent a single letter, and ch can be a single
    // consonant. Require a complete transcription for these spellings.
    let form = match *bytes {
        [b'h', vowel @ (b'a' | b'e' | b'i'), c, end @ (b'i' | b'a')] if shin => consonant(c, false)
            .map(|c| {
                let middle = if vowel == b'i' { "י" } else { "" };
                let ending = if end == b'i' { 'י' } else { 'ה' };
                format!("ש{middle}{c}{ending}")
            }),
        [b'a' | b'e', c, b'a', end] => {
            consonant(c, false)
                .zip(consonant(end, true))
                .map(|(c, end)| {
                    if c == 'י' {
                        format!("איי{end}")
                    } else {
                        format!("א{c}ע{end}")
                    }
                })
        }
        [c, b'a', d, b'e', b'l'] => consonant(c, false)
            .zip(consonant(d, false))
            .map(|(c, d)| format!("{c}{d}אל")),
        [c, b'a', d, e, b'a'] if d == e => consonant(c, false)
            .zip(consonant(d, false))
            .map(|(c, d)| format!("{c}{d}ה")),
        [c, b'o' | b'u', b'a', b'c', b'h'] => consonant(c, false).map(|c| format!("{c}וח")),
        [c, b'a', b'a', b'y', b'a', end] => consonant(c, false)
            .zip(consonant(end, true))
            .map(|(c, end)| format!("{c}עיי{end}")),
        _ => None,
    };
    if form.is_some_and(|name| dict.contains(&name)) {
        return true;
    }
    if !(5..=6).contains(&bytes.len()) {
        return false;
    }
    // A distinct final vowel can turn a common given name into a
    // family name. Check the full form, including the Hebrew ending.
    let ending = match bytes {
        [_, _, _, _, _, b'i'] => Some('י'),
        [_, _, _, _, b'a'] | [_, _, _, _, _, b'a'] => Some('ה'),
        _ => None,
    };
    // A leading vowel can be carried by alef, and consecutive vowels
    // can mark a syllable boundary. For these forms try one fully spelled
    // reading only. Omitting vowels as well would admit many short stems.
    let full = matches!(bytes[0], b'a' | b'e' | b'i')
        || bytes
            .windows(2)
            .any(|pair| matches!(pair, b"ia" | b"ie" | b"io"));
    let bytes = &bytes[..bytes.len() - usize::from(ending.is_some())];
    // In a four-letter base the second vowel is the ending itself.
    let second = if bytes.len() == 4 { 4 } else { bytes.len() - 2 };
    let mut letters = [None; 6];
    for (i, &letter) in bytes.iter().enumerate() {
        if !full && (i == 1 || i == second) {
            letters[i] = match letter {
                b'i' => Some('י'),
                b'o' | b'u' => Some('ו'),
                b'a' | b'e' => None,
                _ => return false,
            };
            continue;
        }
        let last = i + 1 == bytes.len() && ending.is_none();
        let he = match letter {
            b'a' | b'e' if full && (i == 0 || bytes[i - 1] == b'i') => 'א',
            b'a' | b'e' if full => continue,
            b'i' if full => 'י',
            b'o' | b'u' if full => 'ו',
            b'h' if shin && i == 0 => 'ש',
            b'v' if !full && ending.is_some() => 'ו',
            _ => match consonant(letter, last) {
                Some(letter) => letter,
                None => return false,
            },
        };
        letters[i] = Some(he);
    }
    let mut candidate = String::with_capacity(16);
    if full {
        for (i, &letter) in bytes.iter().enumerate() {
            if (i == 0 && letter == b'i') || (letter == b'o' && i > 0 && bytes[i - 1] == b'i') {
                candidate.push('א');
            }
            candidate.extend(letters[i]);
        }
        candidate.extend(ending);
        // Require a near-complete reading. Losing two letters to vowel
        // omission can turn a stray-key typo into an unrelated short word.
        return candidate.chars().count() + 1 >= word.len() && dict.contains(&candidate);
    }
    // Vowels can be omitted independently in unpointed text.
    let vowels = |letter: Option<char>| std::iter::once(None).chain(letter.map(Some));
    for first in vowels(letters[1]) {
        for last in vowels(letters[second]) {
            candidate.clear();
            candidate.extend(letters[0]);
            candidate.extend(first);
            candidate.extend(letters[2..second].iter().flatten());
            candidate.extend(last);
            if second < bytes.len() {
                candidate.extend(letters[second + 1]);
            }
            candidate.extend(ending);
            if dict.contains(&candidate) {
                return true;
            }
            // Both tav and tet can be transcribed as an initial t.
            if bytes[0] == b't' {
                candidate.replace_range(..'ת'.len_utf8(), "ט");
                if dict.contains(&candidate) {
                    return true;
                }
            }
        }
    }
    false
}

/// Evaluate both spelling hypotheses before choosing a layout. An alternate
/// repair accepted without context cannot be vetoed or replaced by context.
/// A rejected candidate remains evidence of ambiguity; failure to accept a
/// Hebrew repair is not evidence that an English repair is correct (or vice versa).
#[allow(clippy::too_many_arguments)]
fn plan_spelling(
    en: Reading,
    he: Reading,
    current: Option<Language>,
    confirmed_layout: Option<Language>,
    case: Case,
    en_dict: Dict,
    he_dict: Dict,
    en_freq: Freq,
    he_freq: Freq,
    context: Option<&crate::complete::PhraseContext>,
    details: &mut String,
) -> SpellingDecision {
    let Some(current) = current else {
        details.push_str("\nSpelling skipped: the current keyboard layout is unknown.");
        return SpellingDecision::silent(None);
    };
    let visible = if current == Language::English {
        en.word
    } else {
        he.word
    };
    if crate::complete::ignored(visible) || crate::complete::learned(visible) {
        details.push_str(
            "\nSpelling skipped: the visible word is an ignored word or a learned undo exception.",
        );
        return SpellingDecision::silent(None);
    }
    let assess_english = |context| {
        if case == Case::Upper {
            crate::spell::Assessment::unchanged(
                "ALL CAPS tokens are protected from English spelling changes.",
            )
        } else if current == Language::English && case == Case::Mixed {
            crate::spell::Assessment::unchanged(
                "Internal capitals suggest a name or identifier; skipped whole-word English spelling.",
            )
        } else if current == Language::Hebrew
            && (crate::complete::ignored(en.word) || crate::complete::learned(en.word))
        {
            crate::spell::Assessment::unchanged(
                "Spelling skipped: the English reading is an ignored word or a learned undo exception.",
            )
        } else if valid_loose(he.word, Language::Hebrew, en_dict, he_dict) {
            crate::spell::Assessment::unchanged(
                "Spelling skipped: the Hebrew reading is a recognized word or prefixed form.",
            )
        } else {
            crate::spell::assess_for_visible(en.word, visible, en_dict, en_freq, context)
        }
    };

    let hebrew_allowed = current == Language::Hebrew
        || (case != Case::Upper
            && !valid_loose(en.word, Language::English, en_dict, he_dict)
            && en_freq.rank(en.word).is_none_or(|rank| rank > 20_000)
            && en.full.chars().count() == he.full.chars().count());
    // Preserve punctuation that was actually typed in English. A period key can
    // represent the Hebrew letter ץ; it must not silently become part of a repair.
    let hebrew_word = if current == Language::English {
        let end = he
            .full
            .char_indices()
            .nth(en.word.chars().count())
            .map_or(he.full.len(), |(index, _)| index);
        &he.full[..end]
    } else {
        he.word
    };
    let assess_hebrew = |context| {
        if valid_loose(he.word, Language::Hebrew, en_dict, he_dict) {
            crate::spell::Assessment::unchanged(
                "Protected Hebrew reading: recognized word or prefix form before boundary trimming.",
            )
        } else if hebrew_allowed {
            // Try the comma key as ת before correcting the shorter word.
            // Only consume it when the repair retains that final letter.
            if current == Language::English && final_tav(en, he) {
                let full = crate::spell::hebrew::assess_for_visible(
                    he.word, visible, he_dict, he_freq, context,
                );
                if full
                    .correction
                    .as_deref()
                    .is_some_and(|word| word.ends_with('ת'))
                {
                    return full;
                }
            }
            crate::spell::hebrew::assess_for_visible(
                hebrew_word,
                visible,
                he_dict,
                he_freq,
                context,
            )
        } else {
            crate::spell::Assessment::unchanged("Hebrew spelling skipped: the English source is protected or the layout readings do not cover the same keys.")
        }
    };
    let omitted_letters = if current == Language::Hebrew {
        he.word
            .chars()
            .count()
            .saturating_sub(en.word.chars().count())
    } else {
        0
    };
    // An exact layout decision has already passed its word, frequency, and
    // history guards. Its target supplies the prior for a composed spelling fix.
    let scoring_layout = confirmed_layout.unwrap_or(current);
    let omitted_letters = if scoring_layout == current {
        omitted_letters
    } else {
        0
    };
    if context.is_some_and(|context| context.previous_word().is_some()) {
        // Checking only the alternate first avoids repeating the expensive
        // native search for ordinary same-layout typos. Bilingual ambiguity and
        // source-letter boundaries still need to pass without phrase evidence.
        let alternate = match current {
            Language::English => assess_hebrew(None),
            Language::Hebrew => assess_english(None),
        };
        if alternate.correction.is_some() {
            let (english, hebrew) = match current {
                Language::English => (assess_english(None), alternate),
                Language::Hebrew => (alternate, assess_hebrew(None)),
            };
            let mut evidence = String::new();
            if spelling_language(
                scoring_layout,
                &english,
                &hebrew,
                omitted_letters,
                None,
                &mut evidence,
            ) == Some(current.other())
            {
                let lang = current.other();
                let lead = spelling_lead(
                    scoring_layout,
                    lang,
                    &english,
                    &hebrew,
                    omitted_letters,
                    None,
                );
                details.push_str(&format!(
                    "\n{}\n{}{evidence}",
                    english.details, hebrew.details
                ));
                details.push_str("\nThe alternate-layout typo repair passed tolerance and bilingual confidence checks without context.");
                let assessment = if lang == Language::English {
                    english
                } else {
                    hebrew
                };
                let Some(correction) = assessment.correction else {
                    return SpellingDecision::silent(assessment.abstain);
                };
                return SpellingDecision::accepted(Proposal {
                    plan: compose_spelling(current, lang, correction),
                    lead,
                    context_scored: true,
                });
            }
        }
    }
    let english = assess_english(context);
    let hebrew = assess_hebrew(context);
    details.push_str(&format!("\n{}\n{}", english.details, hebrew.details));
    let phrase_layout = context.and_then(|context| {
        let previous = context.previous_word()?;
        let supported = |assessment: &crate::spell::Assessment| {
            assessment
                .best
                .as_ref()
                .is_some_and(|best| context.boost(&best.text) >= 2.0)
        };
        if previous.chars().all(|c| c.is_ascii_lowercase())
            && supported(&english)
            && !supported(&hebrew)
        {
            Some(Language::English)
        } else if previous.chars().all(|c| ('א'..='ת').contains(&c))
            && supported(&hebrew)
            && !supported(&english)
        {
            Some(Language::Hebrew)
        } else {
            None
        }
    });
    let lang = match spelling_language(
        scoring_layout,
        &english,
        &hebrew,
        omitted_letters,
        phrase_layout,
        details,
    ) {
        Some(layer) => layer,
        None => {
            return SpellingDecision::silent(bilingual_abstain(
                current,
                &english,
                &hebrew,
                omitted_letters,
                phrase_layout,
            ));
        }
    };
    let lead = spelling_lead(
        scoring_layout,
        lang,
        &english,
        &hebrew,
        omitted_letters,
        phrase_layout,
    );
    let assessment = if lang == Language::English {
        english
    } else {
        hebrew
    };
    let Some(correction) = assessment.correction else {
        return SpellingDecision::silent(assessment.abstain);
    };
    if current == Language::English
        && case == Case::Title
        && crate::spell::reviewed_repair(en.word, en_dict).is_none()
    {
        if let Some(best) = &assessment.best {
            let uncommon = best.rank > FREQ_COMMON_MAX;
            let drops_ending = en
                .word
                .strip_prefix(&best.text)
                .is_some_and(|end| matches!(end, "a" | "i"));
            if (uncommon
                || lang == Language::Hebrew
                || en.word.len() == 4
                || en.word.ends_with("a")
                || best.weak_name_evidence(en.word)
                || drops_ending
                || en.word.starts_with("sh"))
                && possible_hebrew_name(en.word, he_dict)
            {
                details.push_str("\nPreserved a possible Hebrew name. Its Latin spelling resembles a Hebrew dictionary entry and the proposed change lacks strong evidence.");
                return SpellingDecision::silent(Some(Abstain {
                    tag: "possible_hebrew_name",
                    lead: Some(lead),
                }));
            }
            if lang == current && best.risks_name_change(en.word, uncommon) {
                details.push_str("\nPreserved a possible name. The proposed change alters a vowel or has a high edit cost for a capitalized word.");
                return SpellingDecision::silent(Some(Abstain {
                    tag: "possible_name",
                    lead: Some(lead),
                }));
            }
        }
    }
    SpellingDecision::accepted(Proposal {
        plan: compose_spelling(current, lang, correction),
        lead,
        context_scored: true,
    })
}

const BILINGUAL_REQUIRED_LEAD: f32 = 20.0;

fn bilingual_alternate_cost(
    current: Language,
    omitted_letters: usize,
    phrase_layout: Option<Language>,
) -> f32 {
    let layout = if phrase_layout == Some(current.other()) {
        -90.0
    } else {
        90.0
    };
    layout + omitted_letters as f32 * 100.0
}

/// Describe why both languages were left alone, if they were competitive. A
/// language-specific near miss wins over "no candidate"; otherwise a bilingual
/// ambiguity is reported without the typed text.
fn bilingual_abstain(
    current: Language,
    english: &crate::spell::Assessment,
    hebrew: &crate::spell::Assessment,
    omitted_letters: usize,
    phrase_layout: Option<Language>,
) -> Option<Abstain> {
    if let (Some(english_best), Some(hebrew_best)) = (&english.best, &hebrew.best) {
        let cost = bilingual_alternate_cost(current, omitted_letters, phrase_layout);
        let scores = [
            english_best.score
                + if current == Language::English {
                    0.0
                } else {
                    cost
                },
            hebrew_best.score
                + if current == Language::Hebrew {
                    0.0
                } else {
                    cost
                },
        ];
        let native_index = usize::from(current == Language::Hebrew);
        let alternate_index = usize::from(current != Language::Hebrew);
        let native = crate::intent::normalized_lead(&scores, native_index, BILINGUAL_REQUIRED_LEAD);
        let alternate =
            crate::intent::normalized_lead(&scores, alternate_index, BILINGUAL_REQUIRED_LEAD);
        return Some(Abstain {
            tag: "bilingual_ambiguous",
            lead: Some(native.min(alternate)),
        });
    }
    english.abstain.or(hebrew.abstain)
}

/// Confidence is limited by the closest competitor in either language, even
/// if the winning speller had a large lead inside its own candidate list.
fn spelling_lead(
    current: Language,
    selected: Language,
    english: &crate::spell::Assessment,
    hebrew: &crate::spell::Assessment,
    omitted_letters: usize,
    phrase_layout: Option<Language>,
) -> f32 {
    let local = if selected == Language::English {
        english.lead
    } else {
        hebrew.lead
    };
    if let (Some(english), Some(hebrew)) = (&english.best, &hebrew.best) {
        let cost = bilingual_alternate_cost(current, omitted_letters, phrase_layout);
        let scores = [
            english.score
                + if current == Language::English {
                    0.0
                } else {
                    cost
                },
            hebrew.score
                + if current == Language::Hebrew {
                    0.0
                } else {
                    cost
                },
        ];
        let winner = usize::from(selected == Language::Hebrew);
        local.min(crate::intent::normalized_lead(
            &scores,
            winner,
            crate::intent::threshold("bilingual", BILINGUAL_REQUIRED_LEAD),
        ))
    } else {
        local
    }
}

fn spelling_language(
    current: Language,
    english: &crate::spell::Assessment,
    hebrew: &crate::spell::Assessment,
    omitted_letters: usize,
    phrase_layout: Option<Language>,
    details: &mut String,
) -> Option<Language> {
    let required_lead = crate::intent::threshold("bilingual", BILINGUAL_REQUIRED_LEAD);
    let (native, alternate) = if current == Language::English {
        (english, hebrew)
    } else {
        (hebrew, english)
    };
    let alternate_cost = bilingual_alternate_cost(current, omitted_letters, phrase_layout);
    if let (Some(native_best), Some(alternate_best)) = (&native.best, &alternate.best) {
        let alternate_score = alternate_best.score + alternate_cost;
        details.push_str(&format!(
            "\nBilingual spelling: current-layout candidate {:?}: score {:.2}; alternate {:?}: score {:.2} plus layout/word-boundary cost {alternate_cost:.2} ({omitted_letters} source letter keys read as punctuation). Phrase language prior: {phrase_layout:?}. Required lead: {required_lead:.2}.", native_best.text, native_best.score, alternate_best.text, alternate_best.score
        ));
        if native_best.score + required_lead <= alternate_score {
            if native.correction.is_some() {
                return Some(current);
            }
            details.push_str("\nLeft unchanged: the current-language candidate vetoed a layout switch but did not pass its own confidence gates.");
            return None;
        }
        if alternate_score + required_lead <= native_best.score && alternate.correction.is_some() {
            return Some(current.other());
        }
        details.push_str("\nLeft unchanged: competing language repairs remain ambiguous, including candidates rejected by their individual confidence gates.");
        return None;
    }
    if native.correction.is_some() {
        Some(current)
    } else {
        alternate.correction.as_ref().map(|_| current.other())
    }
}

/// Turn any accepted spelling result into the action required by the
/// live layout. This step deliberately has no access to the typed word: once
/// the speller accepts a candidate, composition is a rule of layout context and
/// cannot grow per-word exceptions.
fn compose_spelling(current: Language, target: Language, text: String) -> Plan {
    if current != target {
        Plan::SwitchAndSpell { lang: target, text }
    } else if target == Language::English {
        Plan::Spell { text }
    } else {
        Plan::HebrewSpell { text }
    }
}

/// Run both correction pipelines over a finished key sequence.
///
/// The layout pipeline anchors on the live keyboard layout: a sequence that
/// already reads as a real word in the current layout is never touched, and we
/// switch when the *other* layout yields a confident dictionary word. If that
/// other reading is instead a confident English misspelling, layout switching
/// and spelling correction are applied together. Exact phrases can recover
/// their spaces before the fallback tries correcting the final word alone.
/// `RECAST_SPLIT=0` disables both merged-word behaviors.
///
/// Returns the single [`Fix`] to apply — or `None` to leave the word alone —
/// alongside the language the word turned out to be, which the caller records
/// so the *next* word can be decided with a run behind it. For `Fix::Layout` the
/// layout switch has already happened by the time this returns (and no fix is
/// returned if the OS refused it); [`Fix::LayoutSpelling`] likewise switches
/// first but replaces the word with corrected text rather than replayed keys.
/// For `Fix::Spelling` no layout call is made at all.
///
/// `run` is the language of the words immediately before this one — see
/// [`History`].
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn check_and_correct<K: Copy>(
    keys: &[K],
    to_en: impl Fn(K) -> Option<char>,
    to_he: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    run: Run,
    en_dict: Dict,
    he_dict: Dict,
    current: Option<Language>,
    layout_only: bool,
    switch_layout_to: impl Fn(Language) -> crate::layout::LayoutSwitch,
) -> Outcome {
    check_and_correct_in_context(
        keys,
        to_en,
        to_he,
        shift_of,
        run,
        en_dict,
        he_dict,
        current,
        layout_only,
        None,
        switch_layout_to,
    )
}

/// A declaration is observable before its assignment operator arrives.
/// Abstain for one token, including names that resemble wrong-layout prose.
pub(crate) fn declaration_keyword(word: &str) -> bool {
    matches!(
        word,
        "let" | "mut" | "const" | "var" | "fn" | "def" | "struct" | "enum"
    )
}

/// The live engine supplies phrase evidence from the same uninterrupted field.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_and_correct_in_context<K: Copy>(
    keys: &[K],
    to_en: impl Fn(K) -> Option<char>,
    to_he: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    run: Run,
    en_dict: Dict,
    he_dict: Dict,
    current: Option<Language>,
    layout_only: bool,
    context: Option<&crate::complete::PhraseContext>,
    switch_layout_to: impl Fn(Language) -> crate::layout::LayoutSwitch,
) -> Outcome {
    let visible: Option<String> = current.and_then(|lang| {
        keys.iter()
            .map(|&key| match lang {
                Language::English => to_en(key),
                Language::Hebrew => to_he(key),
            })
            .collect()
    });
    if current == Some(Language::English)
        && (visible.as_deref().is_some_and(declaration_keyword)
            || context
                .and_then(|c| c.previous_word())
                .is_some_and(declaration_keyword))
    {
        return Outcome {
            reason: "Possible declaration",
            details:
                "Preserved a declaration keyword or the next token because it may be an identifier."
                    .into(),
            fix: None,
            lang: None,
            rule: None,
            abstain: None,
        };
    }
    let (start, end) = visible
        .as_deref()
        .map(|text| frame_bounds_for_layout(text, current.unwrap()))
        .unwrap_or((0, keys.len()));
    if visible.as_deref().is_some_and(|text| {
        crate::complete::suppressed(text)
            || (start != 0 && crate::complete::suppressed(undo_word(text, current.unwrap())))
    }) {
        return Outcome {
            reason: "Protected by an undo exception",
            details: "The visible token or its wrapped word was previously restored by undo."
                .into(),
            rule: None,
            fix: None,
            lang: None,
            abstain: None,
        };
    }
    if start != 0 {
        // A quote can be a letter in the other layout (Hebrew apostrophe is
        // the English W key). Preserve confident whole-token decisions first.
        let whole = check_unwrapped_in_context(
            keys,
            &to_en,
            &to_he,
            &shift_of,
            run,
            en_dict,
            he_dict,
            current,
            layout_only,
            context,
            &switch_layout_to,
            true,
        );
        if whole.fix.is_some() {
            return whole;
        }
    }
    let mut result = check_unwrapped_in_context(
        &keys[start..end],
        &to_en,
        &to_he,
        shift_of,
        run,
        en_dict,
        he_dict,
        current,
        layout_only,
        context,
        switch_layout_to,
        true,
    );
    if start != 0 {
        let visible = visible.unwrap();
        let head: String = visible.chars().take(start).collect();
        let tail: String = visible.chars().skip(end).collect();
        result.fix = result.fix.map(|fix| match fix {
            // Leave opening punctuation on screen; the suffix text explicitly
            // preserves closing punctuation even when the target keymap differs.
            Fix::Layout {
                start: inner,
                text,
                lang,
            } => Fix::Layout {
                start: start + inner,
                text: format!("{text}{tail}"),
                lang,
            },
            Fix::LayoutSpelling { text, lang } => Fix::LayoutSpelling {
                text: format!("{head}{text}{tail}"),
                lang,
            },
            Fix::Spelling { text, lang } => Fix::Spelling {
                text: format!("{head}{text}{tail}"),
                lang,
            },
            Fix::Suffix {
                text,
                lang,
                previous_layout,
                kind,
            } => Fix::Suffix {
                text: format!("{head}{text}{tail}"),
                lang,
                previous_layout,
                kind,
            },
        });
        result
            .details
            .push_str("\nOpening and closing word wrappers are preserved.");
    }
    result
}

/// Only opening quotes/brackets form a frame. Paths, operators, and arbitrary
/// identifier prefixes remain part of the token and retain their protections.
pub(crate) fn frame_bounds(text: &str) -> (usize, usize) {
    let chars: Vec<_> = text.chars().collect();
    let start = chars
        .iter()
        .take_while(|c| matches!(c, '(' | '[' | '{' | '\'' | '"'))
        .count();
    if start == 0 || start == chars.len() {
        return (0, chars.len());
    }
    let close = |c| match c {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        c => c,
    };
    let closing: Vec<_> = chars[..start].iter().rev().map(|&c| close(c)).collect();
    let wrapper_end = chars
        .iter()
        .rposition(|c| !matches!(c, '.' | ',' | '!' | '?' | ':' | ';'))
        .map_or(start, |index| index + 1);
    let end = if chars[start..wrapper_end].ends_with(&closing) {
        wrapper_end - closing.len()
    } else {
        chars.len()
    };
    (start, end)
}

pub(crate) fn frame_bounds_for_layout(text: &str, lang: Language) -> (usize, usize) {
    let (start, end) = frame_bounds(text);
    if lang == Language::Hebrew
        && end == text.chars().count()
        && text.chars().take(start).any(|c| c == '\'')
    {
        (0, end)
    } else {
        (start, end)
    }
}

pub(crate) fn without_word_frame(text: &str, language: Language) -> &str {
    let (start, end) = frame_bounds_for_layout(text, language);
    &text[byte_at_char(text, start)..byte_at_char(text, end)]
}

/// Undo exceptions use the automatic word boundaries, including wrappers.
pub(crate) fn undo_word(text: &str, language: Language) -> &str {
    let word = without_word_frame(text, language);
    let last_letter = word.char_indices().rfind(|(_, c)| {
        c.is_alphanumeric() || (language == Language::Hebrew && crate::spell::hebrew::is_mark(*c))
    });
    // Punctuation-only rules may own their brackets, so protect their full key.
    last_letter.map_or(text, |(index, c)| &word[..index + c.len_utf8()])
}

pub(crate) fn completion_matches_prefix(prefix: &str, offer: &str) -> bool {
    let (start, end) = frame_bounds(prefix);
    let prefix: String = prefix.chars().skip(start).take(end - start).collect();
    let (start, end) = frame_bounds(offer);
    let offer: String = offer.chars().skip(start).take(end - start).collect();
    let language = |text: &str| {
        if text.chars().any(|c| ('א'..='ת').contains(&c)) {
            Language::Hebrew
        } else {
            Language::English
        }
    };
    let prefix = quotes::canonical(trim_sentence_punctuation(&prefix, language(&prefix)));
    let offer = quotes::canonical(trim_sentence_punctuation(&offer, language(&offer)));
    !prefix.is_empty() && offer.starts_with(prefix.as_ref())
}

/// Keep contraction prefixes and Hebrew abbreviation quotes inside the word.
pub(crate) fn trim_sentence_punctuation(body: &str, language: Language) -> &str {
    body.trim_end_matches(|c| {
        matches!(c, '.' | ',' | '!' | '?' | ':' | ';' | ')' | ']' | '}')
            || (c == '"' && language == Language::English)
    })
}

/// A completion rule can cover the whole token or the word inside wrappers.
pub(crate) fn completion_abbreviation(
    token: &str,
    language: Language,
) -> Option<(std::ops::Range<usize>, String)> {
    let lookup = |text: &str| {
        crate::complete::longest_abbreviation(text, trim_sentence_punctuation(text, language).len())
    };
    if let Some((end, expansion)) = lookup(token) {
        return Some((0..end, expansion));
    }
    let (start, end) = frame_bounds_for_layout(token, language);
    if start == 0 {
        return None;
    }
    let start = byte_at_char(token, start);
    let (matched, expansion) = lookup(&token[start..byte_at_char(token, end)])?;
    Some((start..start + matched, expansion))
}

fn byte_at_char(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

#[allow(clippy::too_many_arguments)]
fn check_unwrapped_in_context<K: Copy>(
    keys: &[K],
    to_en: impl Fn(K) -> Option<char>,
    to_he: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    run: Run,
    en_dict: Dict,
    he_dict: Dict,
    current: Option<Language>,
    layout_only: bool,
    context: Option<&crate::complete::PhraseContext>,
    switch_layout_to: impl Fn(Language) -> crate::layout::LayoutSwitch,
    allow_split: bool,
) -> Outcome {
    if keys.is_empty() {
        return Outcome {
            reason: "Empty input",
            details: "There is no word to inspect.".into(),
            rule: None,
            fix: None,
            lang: None,
            abstain: None,
        };
    }

    // Build the full English/Hebrew folds once and record where each key's
    // char lands in the resulting `String`s, so the split scan can slice into
    // the precomputed buffers instead of re-walking the key vector.
    //
    // `offsets_*[k]` is the byte offset *after* the first k keys have been
    // folded, so `&full_en[..offsets_en[k]]` is the prefix for `keys[..k]`
    // and `&full_en[offsets_en[k]..]` is the suffix for `keys[k..]`. Same
    // for Hebrew. Length is `keys.len() + 1`.
    //
    // Suffix checks never split recursively. Explicitly disabling the fallback
    // also avoids allocating its offset tables.
    let want_offsets = allow_split && split_enabled();
    let mut full_en = String::with_capacity(keys.len());
    let mut full_he = String::with_capacity(keys.len() * 2);
    let mut offsets_en = Vec::with_capacity(if want_offsets { keys.len() + 1 } else { 0 });
    let mut offsets_he = Vec::with_capacity(if want_offsets { keys.len() + 1 } else { 0 });
    // Shift state of the keys that produced an English *letter*, which is what
    // the case pattern is read off. Digits and punctuation have no case to
    // contribute, and the shift behind a `!` would otherwise read as a capital
    // and break the pattern.
    let mut shifted_en = Vec::with_capacity(keys.len());
    if want_offsets {
        offsets_en.push(0);
        offsets_he.push(0);
    }
    // Where the word ends in each reading: everything after it is the
    // punctuation the user finished with, which the dictionaries must not see
    // and the correction must not eat (see `Reading`).
    let mut word_end_en = 0usize;
    let mut word_end_he = 0usize;
    let mut unmapped_en = false;
    let mut unmapped_he = false;
    for &k in keys {
        let shift = shift_of(k);
        if let Some(c) = to_en(k) {
            full_en.push(c);
            if in_word(c, shift, true) {
                word_end_en = full_en.len();
            }
            // Case is read off letters alone: the shift behind a `!` says
            // nothing about whether the word was capitalized.
            if c.is_ascii_alphabetic() {
                shifted_en.push(shift);
            }
        } else {
            unmapped_en = true;
            full_en.push('\0');
            word_end_en = full_en.len();
        }
        if let Some(c) = to_he(k) {
            full_he.push(c);
            if in_word(c, shift, false) {
                word_end_he = full_he.len();
            }
        } else {
            unmapped_he = true;
            full_he.push('\0');
            word_end_he = full_he.len();
        }
        if want_offsets {
            offsets_en.push(full_en.len());
            offsets_he.push(full_he.len());
        }
    }
    // Unknown alternate characters invalidate that dictionary reading while
    // retaining one character per key for suffix offsets. Never edit an unknown source.
    if match current {
        Some(Language::English) => unmapped_en,
        Some(Language::Hebrew) => unmapped_he,
        None => unmapped_en || unmapped_he,
    } {
        return Outcome {
            reason: "Unmapped key in source reading",
            details: "Correction requires a complete reading of every source key.".into(),
            rule: None,
            fix: None,
            lang: None,
            abstain: None,
        };
    }
    let case = Case::of(&shifted_en);
    let en = Reading::new(&full_en, word_end_en);
    // Prefer an exact word ending in ת. A single comma after a complete
    // Hebrew word can also be punctuation. Leave repeated commas alone.
    if current == Some(Language::English) && final_tav(en, Reading::new(&full_he, word_end_he)) {
        let word = &full_he[..word_end_he];
        let known = |text| {
            valid_target(
                text,
                Language::Hebrew,
                en_dict,
                he_dict,
                en_freq(),
                he_freq(),
            )
        };
        if let Some(shorter) = word
            .strip_suffix('ת')
            .filter(|shorter| !known(word) && known(shorter))
        {
            word_end_he = shorter.len();
        }
    }
    let he = Reading::new(&full_he, word_end_he);

    // What the word says about the language being written, independent of
    // whatever is about to be done to it. A layout switch overrides this below
    // — that decision is the better answer — but for every word the pipelines
    // leave alone, this is the only answer there is.
    let seen = observed(en.word, he.word, en_dict, he_dict);
    let rank_label =
        |rank: Option<u32>| rank.map_or_else(|| "unranked".into(), |rank| rank.to_string());
    let mut details = format!(
        "English reading: {:?}; recognized word/form: {}; frequency rank: {}\nHebrew reading: {:?}; recognized word/form: {}; frequency rank: {}\nCurrent layout: {}. Frequency rank is lower for more common words.",
        en.word, valid_loose(en.word, Language::English, en_dict, he_dict), rank_label(freq_rank(en.word, Language::English, en_freq(), he_freq())),
        he.word, valid_loose(he.word, Language::Hebrew, en_dict, he_dict), rank_label(freq_rank(he.word, Language::Hebrew, en_freq(), he_freq())),
        match current { Some(Language::English) => "English", Some(Language::Hebrew) => "Hebrew", None => "unknown" }
    );
    details.push_str(&format!(
        "\nRecent language history: {}, {} word(s).",
        match run.lang {
            Some(Language::English) => "English",
            Some(Language::Hebrew) => "Hebrew",
            None => "no established language",
        },
        run.len
    ));
    let mut suffix_allowed = want_offsets;
    let planning = plan(
        en,
        he,
        &offsets_en,
        &offsets_he,
        current,
        run,
        case,
        en_dict,
        he_dict,
        en_freq(),
        he_freq(),
        layout_only,
        context,
        &mut details,
        &mut suffix_allowed,
    );
    let Some(plan) = planning.plan else {
        if suffix_allowed {
            if let Some(mut suffix) = check_merged_suffix(
                keys,
                &to_en,
                &to_he,
                &shift_of,
                run,
                en_dict,
                he_dict,
                current,
                layout_only,
                context,
                &switch_layout_to,
                en,
                he,
                &shifted_en,
                &offsets_en,
                &offsets_he,
            ) {
                suffix.details = format!("{details}\nMerged-token fallback: {}", suffix.details);
                return suffix;
            }
        }
        return Outcome {
            reason: planning
                .keep_reason
                .unwrap_or("Protected word or no confident correction under these settings"),
            details,
            rule: None,
            fix: None,
            abstain: planning.abstain,
            // An alternate word that was not inserted must not establish its
            // own language run and eventually justify the rejected switch.
            lang: seen.filter(|&lang| {
                current == Some(lang) || !Config::global().language_preference.disfavours(lang)
            }),
        };
    };

    let (reason, rule) = match &plan {
        Plan::Switch { start: 0, .. } => ("Keyboard-layout correction", "layout"),
        Plan::Switch { .. } => ("Missing-space layout correction", "split"),
        Plan::Spell { .. } => ("English spelling or learned replacement", "spelling"),
        Plan::HebrewSpell { .. } => ("Hebrew spelling or learned replacement", "spelling"),
        Plan::Space { lang, .. } if current != Some(*lang) => {
            ("Keyboard-layout and missing-space correction", "split")
        }
        Plan::Space { .. } => ("Missing-space correction", "spelling"),
        Plan::Expand { .. } => ("Configured abbreviation", "abbreviation"),
        Plan::SwitchAndSpell { .. } => (
            "Keyboard-layout correction with spelling or learned replacement",
            "layout+spelling",
        ),
    };
    let (fix, lang) = match plan {
        Plan::Switch { lang, start } => {
            let switched = switch_layout_to(lang);
            // The corrected word, already spelled in the target language, for
            // platforms that insert text instead of replaying keys. A non-zero
            // `start` only ever comes from the split, which only runs when the
            // offset tables were built.
            let (target, offsets) = match lang {
                Language::English => (en, &offsets_en),
                Language::Hebrew => (he, &offsets_he),
            };
            let mut text = if start == 0 {
                target.full.to_owned()
            } else {
                target.full[offsets[start]..].to_string()
            };
            if let Some(source) = current {
                let source = if source == Language::English { en } else { he };
                preserve_layout_punctuation(&mut text, source, target);
            }
            // Only an English target has capitals to restore; Hebrew has no
            // case at all, so the pattern is meaningless there.
            let text = if lang == Language::English && start == 0 {
                case.apply(&text)
            } else {
                text
            };
            // A live target layout permits replacement even when another event
            // or the OS has already completed the switch. Only failure blocks
            // the rewrite; the visible word may still be in the old layout.
            //
            // The word is still recorded as being in the target language either
            // way. That is what the pipeline concluded about it, and a refusal
            // by the compositor is a fact about the compositor rather than about
            // what the user was writing.
            (
                switched
                    .ready()
                    .then_some(Fix::Layout { start, text, lang }),
                Some(lang),
            )
        }
        Plan::HebrewSpell { text } => (
            Some(Fix::Spelling {
                text: respelled(&text, Case::Lower, he.tail),
                lang: Language::Hebrew,
            }),
            Some(Language::Hebrew),
        ),
        Plan::Space { lang, phrase } => {
            let tail = if current == Some(Language::English) {
                en.tail
            } else {
                he.tail
            };
            let fix = if current == Some(lang) {
                let case = if lang == Language::English {
                    case
                } else {
                    Case::Lower
                };
                Some(Fix::Spelling {
                    text: respelled(phrase, case, tail),
                    lang,
                })
            } else {
                switch_layout_to(lang).ready().then(|| Fix::LayoutSpelling {
                    text: format!("{phrase}{tail}"),
                    lang,
                })
            };
            details.push_str(if fix.is_none() {
                "\nKept the original because the keyboard layout could not change."
            } else if phrase.matches(' ').count() == 1 {
                "\nRestored a missing space."
            } else {
                "\nRestored missing spaces."
            });
            (fix, Some(lang))
        }
        Plan::Expand { text } => {
            let lang = current.unwrap_or(Language::English);
            let text = if lang == Language::English {
                case.apply(&text)
            } else {
                text
            };
            (Some(Fix::Spelling { text, lang }), Some(lang))
        }
        Plan::Spell { text } => {
            // No layout call at all — the word stays in English, only its
            // letters change.
            (
                Some(Fix::Spelling {
                    text: respelled(&text, case, en.tail),
                    lang: Language::English,
                }),
                Some(Language::English),
            )
        }
        Plan::SwitchAndSpell { lang, text } => {
            let switched = switch_layout_to(lang);
            let tail = if lang == Language::Hebrew && text.ends_with('ת') && final_tav(en, he) {
                &en.tail[1..]
            } else {
                en.tail
            };
            let mut text = respelled(
                &text,
                if lang == Language::English {
                    case
                } else {
                    Case::Lower
                },
                tail,
            );
            if lang == Language::English && current == Some(Language::Hebrew) {
                preserve_layout_punctuation(&mut text, he, en);
            }
            (
                switched
                    .ready()
                    .then_some(Fix::LayoutSpelling { text, lang }),
                Some(lang),
            )
        }
    };

    Outcome {
        rule: fix.as_ref().map(|_| rule),
        fix,
        lang,
        reason,
        details,
        abstain: None,
    }
}

/// Try suffixes after recognized prefixes, considering the longest prefix first.
/// Replace the entire merged token with the corrected suffix.
/// Reuse the normal planner so suffixes retain spelling, case, preference,
/// application-mode, and undo protections. Never recursively split a suffix.
#[allow(clippy::too_many_arguments)]
fn check_merged_suffix<K: Copy>(
    keys: &[K],
    to_en: &dyn Fn(K) -> Option<char>,
    to_he: &dyn Fn(K) -> Option<char>,
    shift_of: &dyn Fn(K) -> bool,
    run: Run,
    en_dict: Dict,
    he_dict: Dict,
    current: Option<Language>,
    layout_only: bool,
    context: Option<&crate::complete::PhraseContext>,
    switch_layout_to: &dyn Fn(Language) -> crate::layout::LayoutSwitch,
    en: Reading,
    he: Reading,
    shifted_en: &[bool],
    offsets_en: &[usize],
    offsets_he: &[usize],
) -> Option<Outcome> {
    let current = current?;
    let (visible, offsets) = match current {
        Language::English => (en, offsets_en),
        Language::Hebrew => (he, offsets_he),
    };
    if en.full.chars().count() != keys.len()
        || he.full.chars().count() != keys.len()
        || valid_loose(en.word, Language::English, en_dict, he_dict)
        || valid_loose(he.word, Language::Hebrew, en_dict, he_dict)
        || en_freq().rank(en.word).is_some()
        || he_freq().rank(he.word).is_some()
        || !visible.word.chars().all(|c| match current {
            Language::English => c.is_ascii_alphabetic(),
            Language::Hebrew => ('א'..='ת').contains(&c),
        })
        || crate::complete::suppressed(visible.word)
        || crate::complete::ignored(visible.word)
        || crate::complete::learned(visible.word)
    {
        return None;
    }
    let word_keys = visible.word.chars().count();
    for start in (3..word_keys.saturating_sub(1)).rev() {
        let prefix = &visible.word[..offsets[start]];
        if !valid_strict(prefix, current, en_dict, he_dict)
            || freq_rank(prefix, current, en_freq(), he_freq())
                .is_none_or(|rank| rank > FREQ_COMMON_MAX_RUN)
        {
            continue;
        }
        // The prefix is erased on a merged-token repair. Preserve acronym
        // and identifier casing without counting capitals in the suffix.
        let prefix_case = (current == Language::English).then(|| Case::of(&shifted_en[..start]));
        if matches!(prefix_case, Some(Case::Upper | Case::Mixed)) {
            return None;
        }
        let suffix = &visible.word[offsets[start]..];
        // A missing-space repair preserves the complete phrase. Applying it
        // as a last-word correction would erase the preceding word.
        if blob::spacing_row(suffix).is_some() {
            return None;
        }
        if valid_loose(suffix, current, en_dict, he_dict)
            || crate::complete::suppressed(suffix)
            || crate::complete::ignored(suffix)
            || crate::complete::learned(suffix)
        {
            return None;
        }
        let mut outcome = check_unwrapped_in_context(
            &keys[start..word_keys],
            to_en,
            to_he,
            shift_of,
            run,
            en_dict,
            he_dict,
            Some(current),
            layout_only,
            context,
            // A prefix veto must leave the current layout untouched.
            |_| crate::layout::LayoutSwitch::Switched,
            false,
        );
        // Abbreviations and alternate-layout phrases must cover the whole token.
        if matches!(outcome.rule, Some("abbreviation" | "split")) {
            return None;
        }
        let Some(fix) = outcome.fix.take() else {
            continue;
        };
        // Do not erase a capitalized prefix, change layouts AND guess the
        // spelling of the remaining letters. A short suffix is insufficient
        // evidence even for an exact layout match.
        if prefix_case == Some(Case::Title)
            && (word_keys - start <= SHORT_MAX || matches!(fix, Fix::LayoutSpelling { .. }))
        {
            return None;
        }
        if let Fix::Layout { lang, .. } | Fix::LayoutSpelling { lang, .. } = &fix {
            if !switch_layout_to(*lang).ready() {
                return None;
            }
        }
        outcome.fix = Some(match fix {
            Fix::Layout { text, lang, .. } => Fix::Suffix {
                text: format!("{text}{}", visible.tail),
                lang,
                previous_layout: Some(current),
                kind: FixKind::Layout,
            },
            Fix::Spelling { text, lang } => Fix::Suffix {
                text: format!("{text}{}", visible.tail),
                lang,
                previous_layout: None,
                kind: FixKind::Spelling,
            },
            Fix::LayoutSpelling { text, lang } => Fix::Suffix {
                text: format!("{text}{}", visible.tail),
                lang,
                previous_layout: Some(current),
                kind: FixKind::LayoutSpelling,
            },
            Fix::Suffix { .. } => unreachable!("suffix splitting is disabled"),
        });
        outcome.reason = "Merged-token last-word correction";
        outcome.rule = Some("split");
        outcome.abstain = None;
        outcome.details.push_str(&format!(
            "\nFound a recognized prefix ({prefix:?}, {start} keys); replaced the entire merged token with its corrected final word."
        ));
        return Some(outcome);
    }
    None
}

/// The word `keys` spells, if the pipelines left it alone *only* because the
/// user has it on one of their lists — `ignore.txt` or the session list a
/// previous undo put it on.
///
/// Called when [`check_and_correct`] declined, to arm the optional single-tap
/// unlist gesture. Double-tap layout conversion does not consult these lists.
///
/// The two lists are checked against different readings, and deliberately so.
/// A session entry came from undoing what the user was looking at, so it
/// suppresses the reading under the live layout. `ignore.txt` is the speller's
/// escape hatch and only ever gated the English reading — a word on it that is
/// typed in the wrong layout should still be layout-corrected, so it is not
/// consulted outside English.
pub fn declined_by_list<K: Copy>(
    keys: &[K],
    to_en: impl Fn(K) -> Option<char>,
    to_he: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    current: Option<Language>,
) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let mut full_en = String::with_capacity(keys.len());
    let mut full_he = String::with_capacity(keys.len() * 2);
    let mut word_end_en = 0usize;
    let mut word_end_he = 0usize;
    for &k in keys {
        let shift = shift_of(k);
        if let Some(c) = to_en(k) {
            full_en.push(c);
            if in_word(c, shift, true) {
                word_end_en = full_en.len();
            }
        }
        if let Some(c) = to_he(k) {
            full_he.push(c);
            if in_word(c, shift, false) {
                word_end_he = full_he.len();
            }
        }
    }
    // The lists hold words, so they are asked about the word — the same reading
    // `plan` would have checked them against, punctuation set aside.
    let typed = match current {
        Some(Language::Hebrew) => &full_he[..word_end_he],
        _ => &full_en[..word_end_en],
    };
    if crate::complete::suppressed(typed) {
        return Some(typed.to_string());
    }
    let word_en = &full_en[..word_end_en];
    if current == Some(Language::English)
        && (crate::complete::ignored(word_en) || crate::complete::learned(word_en))
    {
        return Some(word_en.to_string());
    }
    None
}

/// Complete the partial word the user has typed so far, on an explicit request
/// (the completion key — see the platform listeners).
///
/// The caller supplies the tracked word or prefix, without its separators,
/// and the source language's character mapping and dictionary. Unlike automatic
/// correction, this search is explicitly requested; unknown source layouts decline.
///
/// Returns the candidates in offer order (each already capitalized to match
/// what was typed), for the caller to swap in one at a time as the completion
/// key is tapped again. Empty means there is nothing worth offering.
#[cfg(test)]
pub fn complete_candidates<K: Copy>(
    keys: &[K],
    to_char: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    dict: Dict,
    current: Option<Language>,
    context: Option<&crate::complete::PhraseContext>,
) -> Vec<String> {
    completion_offers(keys, to_char, shift_of, dict, current, context, false)
}

pub fn all_completion_candidates<K: Copy>(
    keys: &[K],
    to_char: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    dict: Dict,
    current: Option<Language>,
    context: Option<&crate::complete::PhraseContext>,
) -> Vec<String> {
    completion_offers(keys, to_char, shift_of, dict, current, context, true)
}

fn completion_offers<K: Copy>(
    keys: &[K],
    to_char: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    dict: Dict,
    current: Option<Language>,
    context: Option<&crate::complete::PhraseContext>,
    all: bool,
) -> Vec<String> {
    let Some(current) = current else {
        return Vec::new();
    };
    let config = Config::global();
    if keys.is_empty() || !config.complete_enabled {
        return Vec::new();
    }
    let mut prefix = String::with_capacity(keys.len());
    let mut shifted = Vec::with_capacity(keys.len());
    for &k in keys {
        if let Some(c) = to_char(k) {
            prefix.push(c);
            if c.is_ascii_alphabetic() {
                shifted.push(shift_of(k));
            }
        } else {
            return Vec::new();
        }
    }
    let freq = if current == Language::Hebrew {
        he_freq()
    } else {
        en_freq()
    };
    let abbreviation = completion_abbreviation(&prefix, current);
    let (start, end) = frame_bounds_for_layout(&prefix, current);
    let (start, end) = (byte_at_char(&prefix, start), byte_at_char(&prefix, end));
    let (head, body, tail) = (&prefix[..start], &prefix[start..end], &prefix[end..]);
    let complete = |word: &str| {
        // A rule's punctuation belongs to that rule. Dictionary and saved-word
        // candidates still start from the full literal prefix.
        let exclude = abbreviation
            .as_ref()
            .filter(|(key, _)| key.start == start && key.end == start + word.len())
            .map(|(_, expansion)| expansion.as_str());
        crate::complete::completion_words_for_request(
            word,
            dict,
            freq,
            crate::complete::Ranking {
                context,
                offset: usize::from(abbreviation.is_some()),
                exclude,
                all,
            },
        )
    };
    // A saved identifier such as node.js may own its trailing dot.
    let mut word = body;
    let mut words = complete(word);
    if words.is_empty() {
        let trimmed = trim_sentence_punctuation(body, current);
        if trimmed != word {
            word = trimmed;
            words = complete(word);
        }
    }
    let punctuation = &body[word.len()..];
    if abbreviation.is_none()
        && word.chars().count() >= config.complete_min_len
        && !words.iter().any(|offer| offer.starts_with(word))
    {
        let suggestions = if current == Language::Hebrew {
            crate::spell::hebrew::suggestions(word, dict, freq, context)
        } else {
            crate::spell::suggestions(word, dict, freq, context)
        };
        if !suggestions.is_empty() {
            let mut combined = suggestions;
            for word in words {
                if !combined.contains(&word) {
                    combined.push(word);
                }
            }
            if !all {
                combined.truncate(crate::complete::MAX_CANDIDATES);
            }
            words = combined;
        }
    }
    let case = if current == Language::Hebrew {
        Case::Lower
    } else {
        Case::of(&shifted)
    };
    let expansion = abbreviation.map(|(key, text)| {
        format!(
            "{}{}{}",
            &prefix[..key.start],
            case.apply(&text),
            &prefix[key.end..]
        )
    });
    // Exact completions already agree with these letters. Keep their
    // individual capitals, even when they don't follow a prose pattern.
    let cased_prefix = matches!(case, Case::DoubleInitial | Case::Mixed).then(|| {
        let mut shifts = shifted.iter().copied();
        word.chars()
            .map(|c| {
                if c.is_ascii_alphabetic() && shifts.next() == Some(true) {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect::<String>()
    });
    let mut seen = HashSet::new();
    let offers = words
        .into_iter()
        .map(|candidate| {
            let rendered = cased_prefix
                .as_deref()
                .zip(candidate.strip_prefix(word))
                .map_or_else(
                    || case.apply(&candidate),
                    |(typed, suffix)| format!("{typed}{suffix}"),
                );
            // Saved words can already end in punctuation the user typed.
            let shared = std::iter::once(punctuation.len())
                .chain(punctuation.char_indices().rev().map(|(index, _)| index))
                .find(|&end| rendered.ends_with(&punctuation[..end]))
                .unwrap_or_default();
            format!("{head}{rendered}{}{tail}", &punctuation[shared..])
        })
        .filter(|word| {
            expansion.as_ref() != Some(word)
                && (punctuation.is_empty()
                    || (!word.eq_ignore_ascii_case(&prefix) && seen.insert(word.clone())))
        });
    expansion.iter().cloned().chain(offers).collect()
}

/// Offer spelling alternatives only when the user requests correction. Unlike
/// completion, this may reconsider valid English words and short misspellings;
/// automatic spelling settings and dictionary protection remain unchanged.
pub fn correction_candidates<K: Copy>(
    keys: &[K],
    to_char: impl Fn(K) -> Option<char>,
    shift_of: impl Fn(K) -> bool,
    dict: Dict,
    current: Option<Language>,
    context: Option<&crate::complete::PhraseContext>,
) -> Vec<String> {
    let Some(current) = current.filter(|_| !keys.is_empty()) else {
        return Vec::new();
    };
    let mut full = String::with_capacity(keys.len());
    let mut shifted = Vec::with_capacity(keys.len());
    for &key in keys {
        let Some(c) = to_char(key) else {
            return Vec::new();
        };
        full.push(c);
        if c.is_ascii_alphabetic() {
            shifted.push(shift_of(key));
        }
    }
    let (start, end) = frame_bounds_for_layout(&full, current);
    let (start, end) = (byte_at_char(&full, start), byte_at_char(&full, end));
    let (head, body, frame_tail) = (&full[..start], &full[start..end], &full[end..]);
    let mut word_end = 0;
    for (index, c) in body.char_indices() {
        // Keep a quote attached to its letter so the Hebrew speller can
        // protect that letter. Punctuation beyond the word stays outside.
        let attached = current == Language::Hebrew
            && index == word_end
            && crate::spell::hebrew::is_spelling_decoration(c);
        if c.is_alphanumeric() || attached {
            word_end = index + c.len_utf8();
        }
    }
    let reading = Reading::new(body, word_end);
    let (words, case, freq) = match current {
        Language::English => (
            crate::spell::correction_suggestions(reading.word, dict, en_freq(), context),
            Case::of(&shifted),
            en_freq(),
        ),
        Language::Hebrew => (
            crate::spell::hebrew::correction_suggestions(reading.word, dict, he_freq(), context),
            Case::Lower,
            he_freq(),
        ),
    };
    let phrase = spacing::suggestion(
        spacing::Input {
            reading,
            lang: current,
            dict,
            freq,
        },
        case,
    );
    phrase
        .into_iter()
        .map(str::to_owned)
        .chain(words)
        .map(|word| format!("{head}{}{frame_tail}", respelled(&word, case, reading.tail)))
        .collect()
}

/// Test-only builders: assemble the same sorted-blob layout `build.rs` writes,
/// from a handful of words, and leak it so it has the `'static` lifetime the
/// real (binary-embedded) lists have.
#[cfg(test)]
impl Dict {
    pub(crate) fn of(words: &[&str]) -> Dict {
        let mut words: Vec<_> = words.iter().map(|word| quotes::canonical(word)).collect();
        words.sort_unstable();
        words.dedup();
        Dict::new(Box::leak(words.join("\n").into_boxed_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn plan_option(
        en: Reading<'_>,
        he: Reading<'_>,
        offsets_en: &[usize],
        offsets_he: &[usize],
        current: Option<Language>,
        run: Run,
        case: Case,
        en_dict: Dict,
        he_dict: Dict,
        en_freq: Freq,
        he_freq: Freq,
        layout_only: bool,
        context: Option<&crate::complete::PhraseContext>,
        details: &mut String,
        suffix_allowed: &mut bool,
    ) -> Option<Plan> {
        plan(
            en,
            he,
            offsets_en,
            offsets_he,
            current,
            run,
            case,
            en_dict,
            he_dict,
            en_freq,
            he_freq,
            layout_only,
            context,
            details,
            suffix_allowed,
        )
        .plan
    }

    fn select_plan_option(
        candidates: Vec<Proposal>,
        en: Reading<'_>,
        he: Reading<'_>,
        current: Option<Language>,
        context: Option<&crate::complete::PhraseContext>,
        details: &mut String,
    ) -> Option<Plan> {
        select_plan(candidates, en, he, current, context, details, None).plan
    }

    fn dict(words: &[&str]) -> Dict {
        Dict::of(words)
    }

    /// Empty frequency list — with these, the tie-break is inert and every test
    /// below exercises the pure dictionary logic unchanged.
    fn nofreq() -> Freq {
        Freq::EMPTY
    }

    /// Frequency list from `(word, rank)` pairs (rank 0 = most common).
    fn freq(entries: &[(&str, u32)]) -> Freq {
        Freq::of(entries)
    }

    #[test]
    fn alternate_layout_matches_override_context_favoring_the_visible_text() {
        for (en_word, he_word, current, target, target_rank, exact) in [
            ("akuo", "שלום", Language::English, "שלום", 10_000, true),
            ("hello", "יקךךם", Language::Hebrew, "hello", 10_000, true),
            ("akuj", "שלוח", Language::English, "שלום", 2_000, false),
            ("caxe", "בשסק", Language::Hebrew, "cake", 0, false),
        ] {
            let (visible, first, last) = if current == Language::English {
                (en_word, "earlier", "context")
            } else {
                (he_word, "קודם", "הקשר")
            };
            // The longer phrase strongly favors the literal reading beyond
            // the diffuse evidence already available from the previous word.
            let mut rows = [
                format!("{visible}\t90\t10000"),
                format!("{target}\t2\t10000"),
                format!("{first}\t100\t10000"),
                format!("{last}\t1000\t10000"),
                format!("{first} {last}\t100\t100"),
                format!("{first} {last} {visible}\t90\t100"),
                format!("{last} {visible}\t90\t1000"),
            ];
            rows.sort_unstable();
            let model = Box::leak(rows.join("\n").into_boxed_str());
            let mut context = crate::complete::PhraseContext::with_model(model);
            for word in [first, last] {
                context.observe(word, false);
            }
            assert_eq!(context.automatic_discount(visible), 8.0);
            assert_eq!(context.automatic_discount(target), 0.0);

            let target_lang = current.other();
            let (en, he, en_f, he_f) = if target_lang == Language::English {
                (
                    dict(&[target]),
                    dict(&[]),
                    freq(&[(target, target_rank)]),
                    nofreq(),
                )
            } else {
                (
                    dict(&[]),
                    dict(&[target]),
                    nofreq(),
                    freq(&[(target, target_rank)]),
                )
            };
            if !exact {
                let contextual = if target_lang == Language::English {
                    crate::spell::assess_for_visible(en_word, visible, en, en_f, Some(&context))
                } else {
                    crate::spell::hebrew::assess_for_visible(
                        he_word,
                        visible,
                        he,
                        he_f,
                        Some(&context),
                    )
                };
                assert_eq!(
                    contextual.correction, None,
                    "the conflicting context must be strong enough to veto the local repair: {}",
                    contextual.details,
                );
            }
            let expected = if exact {
                Plan::Switch {
                    lang: target_lang,
                    start: 0,
                }
            } else {
                Plan::SwitchAndSpell {
                    lang: target_lang,
                    text: target.into(),
                }
            };
            for history in [None, Some(&context)] {
                let mut details = String::new();
                assert_eq!(
                    plan_option(
                        Reading::of(en_word),
                        Reading::of(he_word),
                        &[],
                        &[],
                        Some(current),
                        Run::default(),
                        Case::Lower,
                        en,
                        he,
                        en_f,
                        he_f,
                        false,
                        history,
                        &mut details,
                        &mut true,
                    ),
                    Some(expected.clone()),
                    "{en_word:?} / {he_word:?}: {details}",
                );
                assert!(details.contains("takes precedence over contextual intent"));
            }
        }
    }

    #[test]
    fn joint_intent_compares_learned_inferred_and_literal_actions() {
        let model = "at\t100\t1000\nat the\t100\t100\nat the bank\t12\t100\nband\t20\t1000\nbank\t20\t1000\nthe\t100\t1000\nthe band\t12\t100\nthe bank\t12\t100\n";
        let mut context = crate::complete::PhraseContext::with_model(model);
        for word in ["at", "the"] {
            context.observe(word, false);
        }
        let learned = Plan::Spell {
            text: "band".into(),
        };
        let inferred = Plan::Spell {
            text: "bank".into(),
        };
        let en = Reading::new("baxk", 4);
        let he = Reading::new("נשסל", "נשסל".len());
        let mut details = String::new();
        let proposal = |plan| Proposal {
            plan,
            lead: 12.0,
            context_scored: false,
        };
        let proposals = vec![proposal(learned.clone()), proposal(inferred.clone())];
        assert_eq!(
            select_plan_option(
                proposals.clone(),
                en,
                he,
                Some(Language::English),
                None,
                &mut details
            ),
            None,
            "conflicting equally supported actions must abstain",
        );
        assert_eq!(
            select_plan_option(
                proposals,
                en,
                he,
                Some(Language::English),
                Some(&context),
                &mut details
            ),
            Some(inferred.clone()),
            "longer context can outweigh a learned replacement",
        );
        assert_eq!(
            select_plan_option(
                vec![proposal(learned.clone())],
                Reading::new("bank", 4),
                he,
                Some(Language::English),
                Some(&context),
                &mut details
            ),
            None,
            "context can favor preserving the literal token",
        );
        assert_eq!(
            select_plan_option(
                vec![proposal(inferred.clone()), proposal(inferred.clone())],
                en,
                he,
                Some(Language::English),
                None,
                &mut details
            ),
            Some(inferred.clone()),
            "equivalent actions are not competing alternatives",
        );
        assert_eq!(
            select_plan_option(
                vec![
                    Proposal {
                        plan: learned.clone(),
                        lead: 5.0,
                        context_scored: true
                    },
                    Proposal {
                        plan: inferred.clone(),
                        lead: 16.0,
                        context_scored: true
                    },
                ],
                en,
                he,
                Some(Language::English),
                None,
                &mut details
            ),
            Some(inferred),
            "real evidence distinguishes a strong repair from a barely accepted pair",
        );
        assert_eq!(
            select_plan_option(
                vec![proposal(learned.clone())],
                Reading::new("bank", 4),
                he,
                None,
                Some(&context),
                &mut details
            ),
            Some(learned),
            "an unknown layout cannot invent an English literal for contextual scoring",
        );
        let split = Plan::Switch {
            lang: Language::Hebrew,
            start: 2,
        };
        assert_eq!(
            select_plan_option(
                vec![proposal(split.clone())],
                en,
                he,
                Some(Language::English),
                Some(&context),
                &mut details
            ),
            select_plan_option(
                vec![proposal(split)],
                en,
                he,
                Some(Language::English),
                None,
                &mut details
            ),
            "split actions without visible suffixes never score Debug text as words",
        );
    }

    #[test]
    fn language_preference_requires_common_targets_in_both_directions() {
        for (preference, target_lang, en_text, he_text) in [
            (
                LanguagePreference::English,
                Language::Hebrew,
                "akuo",
                "שלום",
            ),
            (
                LanguagePreference::Hebrew,
                Language::English,
                "hello",
                "יקךךם",
            ),
            (LanguagePreference::English, Language::Hebrew, "zv", "זה"),
            (LanguagePreference::Hebrew, Language::English, "the", "איק"),
        ] {
            let short = en_text.chars().count() <= 3;
            let target = if target_lang == Language::English {
                en_text
            } else {
                he_text
            };
            let candidate = Plan::Switch {
                lang: target_lang,
                start: 0,
            };
            let allows = |preference, current, run, rank: Option<u32>| {
                let ranks = rank.map_or(nofreq(), |rank| freq(&[(target, rank)]));
                preference_allows_plan(
                    &candidate,
                    preference,
                    Reading::of(en_text),
                    Reading::of(he_text),
                    &[],
                    &[],
                    current,
                    run,
                    dict(&[]),
                    dict(&[]),
                    if target_lang == Language::English {
                        ranks
                    } else {
                        nofreq()
                    },
                    if target_lang == Language::Hebrew {
                        ranks
                    } else {
                        nofreq()
                    },
                    &mut String::new(),
                )
            };
            let current = Some(target_lang.other());
            assert!(allows(
                LanguagePreference::Balanced,
                current,
                Run::default(),
                None
            ));
            let toward_preference = if target_lang == Language::English {
                LanguagePreference::English
            } else {
                LanguagePreference::Hebrew
            };
            assert!(allows(toward_preference, current, Run::default(), None));
            assert!(allows(preference, Some(target_lang), Run::default(), None));
            assert!(!allows(preference, current, Run::default(), None));
            let limit = if short { 500 } else { 5_000 };
            assert!(allows(preference, current, Run::default(), Some(limit)));
            assert!(!allows(
                preference,
                current,
                Run::default(),
                Some(limit + 1)
            ));
            assert!(!allows(preference, None, Run::default(), Some(limit + 1)));
            assert!(!allows(
                preference,
                current,
                Run {
                    lang: Some(target_lang),
                    len: 1
                },
                Some(limit + 1)
            ));
            assert!(!allows(
                preference,
                current,
                Run {
                    lang: current,
                    len: 8
                },
                Some(limit + 1)
            ));
            let run = Run {
                lang: Some(target_lang),
                len: 2,
            };
            let relaxed_limit = if short { 5_000 } else { 20_000 };
            assert!(allows(preference, current, run, Some(relaxed_limit)));
            assert!(!allows(preference, current, run, Some(relaxed_limit + 1)));
            assert!(!allows(preference, current, run, None));
        }
    }

    #[test]
    fn language_preference_protects_words_and_checks_combined_and_split_targets() {
        let check = |candidate: &Plan, en_text: &str, he_text: &str, run, en, he, en_f, he_f| {
            let offsets_en: Vec<_> = en_text
                .char_indices()
                .map(|(i, _)| i)
                .chain([en_text.len()])
                .collect();
            let offsets_he: Vec<_> = he_text
                .char_indices()
                .map(|(i, _)| i)
                .chain([he_text.len()])
                .collect();
            preference_allows_plan(
                candidate,
                LanguagePreference::English,
                Reading::of(en_text),
                Reading::of(he_text),
                &offsets_en,
                &offsets_he,
                Some(Language::English),
                run,
                en,
                he,
                en_f,
                he_f,
                &mut String::new(),
            )
        };
        let empty = dict(&[]);
        let exact = Plan::Switch {
            lang: Language::Hebrew,
            start: 0,
        };
        let known_source = dict(&["form"]);
        assert!(!check(
            &exact,
            "form",
            "שלום",
            Run::default(),
            known_source,
            empty,
            nofreq(),
            freq(&[("שלום", 1)])
        ));
        assert!(check(
            &exact,
            "form",
            "שלום",
            Run {
                lang: Some(Language::Hebrew),
                len: 2
            },
            known_source,
            empty,
            nofreq(),
            freq(&[("שלום", 1)])
        ));
        // A supported prefix may use a common stem without inventing a rank
        // for an unranked word that has no dictionary stem.
        assert!(check(
            &exact,
            "kakuo",
            "לשלום",
            Run::default(),
            empty,
            dict(&["שלום"]),
            nofreq(),
            freq(&[("שלום", 200)])
        ));
        assert!(!check(
            &exact,
            "kakuo",
            "לשלום",
            Run::default(),
            empty,
            empty,
            nofreq(),
            freq(&[("שלום", 200)])
        ));
        let repair = Plan::SwitchAndSpell {
            lang: Language::Hebrew,
            text: "אינטרנט".into(),
        };
        assert!(check(
            &repair,
            "thbyrbhy",
            "אינטרניט",
            Run::default(),
            empty,
            empty,
            nofreq(),
            freq(&[("אינטרנט", 5_000)])
        ));
        assert!(!check(
            &repair,
            "thbyrbhy",
            "אינטרניט",
            Run::default(),
            empty,
            empty,
            nofreq(),
            freq(&[("אינטרנט", 5_001)])
        ));
        assert!(check(
            &repair,
            "thbyrbhy",
            "אינטרניט",
            Run {
                lang: Some(Language::Hebrew),
                len: 2
            },
            empty,
            empty,
            nofreq(),
            freq(&[("אינטרנט", 20_000)])
        ));
        let short_repair = Plan::SwitchAndSpell {
            lang: Language::Hebrew,
            text: "שלום".into(),
        };
        assert!(!check(
            &short_repair,
            "akuoo",
            "שלוםם",
            Run::default(),
            empty,
            empty,
            nofreq(),
            freq(&[("שלום", 1)])
        ));
        let split = Plan::Switch {
            lang: Language::Hebrew,
            start: 3,
        };
        assert!(check(
            &split,
            "fooakuo",
            "כםםשלום",
            Run::default(),
            empty,
            empty,
            nofreq(),
            freq(&[("שלום", 5_000)])
        ));
        assert!(!check(
            &split,
            "fooakuo",
            "כםםשלום",
            Run::default(),
            empty,
            empty,
            nofreq(),
            freq(&[("שלום", 5_001)])
        ));
        for candidate in [
            Plan::Expand {
                text: "שלום".into(),
            },
            Plan::Spell {
                text: "hello".into(),
            },
            Plan::HebrewSpell {
                text: "שלום".into(),
            },
        ] {
            assert!(check(
                &candidate,
                "unknown",
                "לאידוע",
                Run::default(),
                empty,
                empty,
                nofreq(),
                nofreq()
            ));
        }
    }

    #[test]
    fn correction_gesture_preserves_case_suffixes_and_trailing_punctuation() {
        for (typed, expected) in [
            ("form", "from"),
            ("Form,", "From,"),
            ("FORM!", "FROM!"),
            ("hte", "the"),
            ("Recieve's!", "Receive's!"),
        ] {
            let keys: Vec<_> = typed
                .chars()
                .map(|c| (c.to_ascii_lowercase(), c.is_ascii_uppercase() || c == '!'))
                .collect();
            let offers = correction_candidates(
                &keys,
                |key| Some(key.0),
                |key| key.1,
                en_dict(),
                Some(Language::English),
                None,
            );
            assert_eq!(
                offers.first().map(String::as_str),
                Some(expected),
                "{typed}: {offers:?}"
            );
            assert!(!offers.is_empty());
            assert!(!offers.iter().any(|word| word == typed));
        }
        let keys: Vec<_> = "תודדה!".chars().collect();
        let offers = correction_candidates(
            &keys,
            Some,
            |_| false,
            he_dict(),
            Some(Language::Hebrew),
            None,
        );
        assert_eq!(offers.first().map(String::as_str), Some("תודה!"));
        assert!(correction_candidates(&keys, Some, |_| false, he_dict(), None, None).is_empty());
        assert!(correction_candidates(
            &keys,
            |_| None,
            |_| false,
            he_dict(),
            Some(Language::Hebrew),
            None,
        )
        .is_empty());
    }

    #[test]
    fn incomplete_layout_readings_never_become_truncated_dictionary_hits() {
        for missing_source in [false, true] {
            let keys: Vec<usize> = (0..if missing_source { 4 } else { 5 }).collect();
            let result = check_and_correct(
                &keys,
                |key| {
                    if missing_source && key == 0 {
                        None
                    } else {
                        Some('z')
                    }
                },
                |key| {
                    if missing_source {
                        "שלום".chars().nth(key)
                    } else {
                        key.checked_sub(1).and_then(|i| "שלום".chars().nth(i))
                    }
                },
                |_| false,
                Run::default(),
                Dict::new(""),
                Dict::of(&["שלום"]),
                Some(Language::English),
                false,
                |_| crate::layout::LayoutSwitch::Switched,
            );
            assert!(result.fix.is_none(), "{}", result.details);
        }
        // A missing alternate mapping must still allow safe in-language spelling.
        let keys: Vec<_> = "recieve".chars().collect();
        let result = check_and_correct(
            &keys,
            Some,
            |_| None,
            |_| false,
            Run::default(),
            en_dict(),
            he_dict(),
            Some(Language::English),
            false,
            |_| crate::layout::LayoutSwitch::Switched,
        );
        assert!(matches!(result.fix, Some(Fix::Spelling { ref text, .. }) if text == "receive"));
    }

    #[test]
    fn exact_completion_strength_uses_word_text_and_equivalent_quotes() {
        for (prefix, offer) in [
            ("keyb,", "keyboard,"),
            ("(keyb.)", "(keyboard.)"),
            ("משמע!", "משמעות!"),
            ("ג׳י", "ג'ירפה"),
            ("צה״", "צה\"ל"),
        ] {
            assert!(
                completion_matches_prefix(prefix, offer),
                "{prefix}: {offer}"
            );
        }
        assert!(!completion_matches_prefix("...", "keyboard"));
        assert!(!completion_matches_prefix("keyb,", "keychain,"));
    }

    #[test]
    fn completions_preserve_sentence_punctuation_and_wrappers() {
        for (lang, prefix, target, dictionary) in [
            (Language::English, "keyb", "keyboard", en_dict()),
            (Language::Hebrew, "משמע", "משמעות", he_dict()),
        ] {
            for (head, tail) in [("", ","), ("", "."), ("(", ",)"), ("[", "?!]")] {
                let keys: Vec<_> = format!("{head}{prefix}{tail}").chars().collect();
                let offers =
                    all_completion_candidates(&keys, Some, |_| false, dictionary, Some(lang), None);
                let expected = format!("{head}{target}{tail}");
                assert!(offers.contains(&expected), "missing {expected}");
            }
        }
    }

    #[test]
    fn quoted_hebrew_completions_survive_public_word_framing() {
        for (prefix, expected) in [
            ("ג׳י", "ג׳ירפה"),
            ("ג'י", "ג'ירפה"),
            ("צה״", "צה״ל"),
            ("צה\"", "צה\"ל"),
        ] {
            let keys: Vec<_> = prefix.chars().collect();
            let offers = all_completion_candidates(
                &keys,
                Some,
                |_| false,
                Dict::of(&["ג'ירפה", "צה\"ל"]),
                Some(Language::Hebrew),
                None,
            );
            assert!(
                offers.iter().any(|word| word == expected),
                "{prefix}: {offers:?}"
            );
        }
    }

    #[test]
    fn wrapped_hebrew_correction_cannot_delete_a_marked_letter() {
        let keys: Vec<_> = "(שלוםזַ)".chars().collect();
        let offers = correction_candidates(
            &keys,
            Some,
            |_| false,
            Dict::of(&["שלום"]),
            Some(Language::Hebrew),
            None,
        );
        assert!(!offers.contains(&"(שלוםַ)".to_owned()), "{offers:?}");
    }

    #[test]
    fn apostrophe_completion_case_comes_only_from_letters() {
        for (typed, expected) in [("Don'", "Don't"), ("DON'", "DON'T")] {
            let keys: Vec<_> = typed
                .chars()
                .map(|c| (c.to_ascii_lowercase(), c.is_ascii_uppercase()))
                .collect();
            let offers = complete_candidates(
                &keys,
                |key| Some(key.0),
                |key| key.1,
                en_dict(),
                Some(Language::English),
                None,
            );
            assert_eq!(
                offers.first().map(String::as_str),
                Some(expected),
                "{typed}"
            );
        }
    }

    #[test]
    fn english_apostrophe_targets_need_dictionary_and_frequency_evidence() {
        let en = dict(&[
            "keyboard", "you", "cant", "wont", "shant", "hello", "class", "test", "i", "im", "id",
            "ill", "ive", "am", "all", "ave",
        ]);
        let he = dict(&["שלום"]);
        let ranks = freq(&[
            ("keyboard", 100),
            ("youll", 30_000),
            ("im", 100),
            ("id", 100),
        ]);
        for text in [
            "keyboard's",
            "you'll",
            "can't",
            "won't",
            "shan't",
            "i'm",
            "i'd",
            "i'll",
            "i've",
        ] {
            assert!(valid_target(
                text,
                Language::English,
                en,
                he,
                ranks,
                nofreq()
            ));
            assert!(valid_loose(text, Language::English, en, he));
            assert_eq!(
                decide_known(
                    text,
                    "זזזזזז",
                    Language::Hebrew,
                    Run::default(),
                    en,
                    he,
                    ranks,
                    nofreq()
                ),
                Some(Language::English),
                "{text}"
            );
            assert_eq!(
                decide_unknown(text, "זזזזזז", Run::default(), en, he, ranks, nofreq()),
                Some(Language::English),
                "{text}"
            );
            assert_eq!(
                decide_known(
                    text,
                    "שלום",
                    Language::Hebrew,
                    Run::default(),
                    en,
                    he,
                    ranks,
                    freq(&[("שלום", 100)])
                ),
                None,
                "a common current Hebrew word must win over {text}"
            );
        }
        for text in ["keyboard's", "you'll"] {
            for ranks in [
                nofreq(),
                freq(&[
                    ("keyboard", INFERRED_STEM_MAX_RANK + 1),
                    ("youll", INFERRED_STEM_MAX_RANK + 1),
                ]),
            ] {
                assert!(!valid_target(
                    text,
                    Language::English,
                    en,
                    he,
                    ranks,
                    nofreq()
                ));
            }
        }
        for text in [
            "keyb'oard",
            "keyboard''s",
            "keyboard_1's",
            "1's",
            "qzrrr's",
            "keyboard've",
            "keyboardn't",
            "clas's",
            "tes't",
            "a'm",
            "a'll",
            "a've",
            "i're",
            "i'n't",
            "i's",
        ] {
            assert!(
                !valid_target(text, Language::English, en, he, ranks, nofreq()),
                "{text}"
            );
        }
        assert_eq!(
            freq_rank("keyboard's", Language::English, ranks, nofreq()),
            Some(100)
        );
        assert_eq!(
            freq_rank("you'll", Language::English, ranks, nofreq()),
            Some(30_000)
        );
        // Productive possessives are structural, not a list of favored words.
        for letter in b'a'..=b'z' {
            let stem = format!("ba{}er", char::from(letter));
            let text = format!("{stem}'s");
            assert!(valid_target(
                &text,
                Language::English,
                dict(&[&stem]),
                he,
                freq(&[(&stem, 100)]),
                nofreq()
            ));
        }
    }

    #[test]
    fn layout_and_completion_preserve_wrappers_across_vocabulary_families() {
        fn physical_keys(text: &str) -> Vec<(char, char, bool)> {
            text.chars()
                .map(|c| {
                    #[cfg(target_os = "linux")]
                    let (en, he, shift) = {
                        let (key, shift) = crate::keymap::english_char_to_evkey_shifted(c).unwrap();
                        (
                            crate::keymap::evkey_to_english_char_shifted(key, shift),
                            crate::keymap::evkey_to_hebrew_char(key),
                            shift,
                        )
                    };
                    #[cfg(not(target_os = "linux"))]
                    let (en, he, shift) = {
                        let (key, shift) = crate::keymap::english_char_to_key(c).unwrap();
                        (
                            crate::keymap::key_to_english_char_shifted(key, shift),
                            crate::keymap::key_to_hebrew_char(key),
                            shift,
                        )
                    };
                    (
                        en.unwrap(),
                        crate::keymap::hebrew_char_shifted(en, he, shift).unwrap(),
                        shift,
                    )
                })
                .collect()
        }
        let plan = |keys: &[(char, char, bool)], current| {
            check_and_correct(
                keys,
                |key| Some(key.0),
                |key| Some(key.1),
                |key| key.2,
                Run::default(),
                en_dict(),
                he_dict(),
                Some(current),
                true,
                |_| crate::layout::LayoutSwitch::Switched,
            )
        };
        let mut checked = 0;
        for (target, freq, dict) in [
            (Language::English, en_freq(), en_dict()),
            (Language::Hebrew, he_freq(), he_dict()),
        ] {
            let mut words = Vec::new();
            freq.for_each_with_prefix("", |word, rank| {
                if rank <= 10_000
                    && (4..=15).contains(&word.chars().count())
                    && dict.contains(word)
                    && word.chars().all(|c| {
                        if target == Language::English {
                            c.is_ascii_lowercase()
                        } else {
                            ('א'..='ת').contains(&c)
                        }
                    })
                {
                    words.push(word.to_owned());
                }
            });
            for word in words.iter().step_by(61).take(70) {
                let physical = if target == Language::English {
                    word.clone()
                } else {
                    crate::keymap::hebrew_text_to_physical_english(word).unwrap()
                };
                let bare = physical_keys(&physical);
                if !matches!(plan(&bare, target.other()).fix, Some(Fix::Layout { ref text, .. }) if text == word)
                {
                    continue;
                }
                for (head, tail) in [
                    ("(", ")"),
                    ("[", "]"),
                    ("\"", "\""),
                    ("'", "'"),
                    ("([", "])"),
                ] {
                    // Apple Hebrew has a geresh key, not a bare ASCII apostrophe.
                    if cfg!(target_os = "macos") && target == Language::English && head == "'" {
                        continue;
                    }
                    let source_physical = |text: &str| {
                        if target.other() == Language::Hebrew {
                            crate::keymap::hebrew_text_to_physical_english(text).unwrap()
                        } else {
                            text.to_owned()
                        }
                    };
                    let mut keys = physical_keys(&source_physical(head));
                    keys.extend(bare.iter().copied());
                    keys.extend(physical_keys(&source_physical(tail)));
                    let visible: String = keys
                        .iter()
                        .map(|key| {
                            if target.other() == Language::English {
                                key.0
                            } else {
                                key.1
                            }
                        })
                        .collect();
                    let result = plan(&keys, target.other());
                    let after = match result.fix {
                        Some(Fix::Layout { start, text, .. }) => {
                            format!("{}{text}", visible.chars().take(start).collect::<String>())
                        }
                        Some(
                            Fix::Spelling { text, .. }
                            | Fix::LayoutSpelling { text, .. }
                            | Fix::Suffix { text, .. },
                        ) => text,
                        None => panic!(
                            "wrapped layout miss: {target:?} {word:?} {head:?}; {}",
                            result.details
                        ),
                    };
                    assert_eq!(after, format!("{head}{word}{tail}"));
                    checked += 1;
                }
            }
        }
        assert!(checked > 300, "too little wrapper coverage: {checked}");
        for (lang, prefix, dict) in [
            (Language::English, "keyb", en_dict()),
            (Language::English, "trans", en_dict()),
            (Language::Hebrew, "משמע", he_dict()),
        ] {
            let raw: Vec<_> = prefix.chars().collect();
            let plain = all_completion_candidates(&raw, Some, |_| false, dict, Some(lang), None);
            assert!(!plain.is_empty());
            for (head, tail) in [("(", ")"), ("[", "]"), ("\"", "\""), ("'", "'")] {
                let wrapped: Vec<_> = format!("{head}{prefix}{tail}").chars().collect();
                let offers =
                    all_completion_candidates(&wrapped, Some, |_| false, dict, Some(lang), None);
                assert_eq!(
                    offers,
                    plain
                        .iter()
                        .map(|word| format!("{head}{word}{tail}"))
                        .collect::<Vec<_>>()
                );
            }
        }
        eprintln!("Wrapper coverage: {checked} generated bilingual layout cases.");
    }

    #[test]
    fn wrong_layout_apostrophe_forms_keep_case_punctuation_and_atomic_switch() {
        for (english, hebrew) in [
            ("don't", "גםמ,א"),
            ("couldn't", "בםוךגמ,א"),
            ("can't", "בשמ,א"),
            ("won't", "'םמ,א"),
            ("shan't", "דישמ,א"),
            ("we're", "'ק,רק"),
            ("you'll", "טםו,ךך"),
            ("keyboard's", "לקטנםשרג,ד"),
            ("organisation's", "םרעשמןדשאןםמ,ד"),
            ("Keyboard's!", "לקטנםשרג,ד1"),
            ("i'm", "ן,צ"),
            ("i'd", "ן,ג"),
            ("i'll", "ן,ךך"),
            ("i've", "ן,הק"),
            ("I'm", "ן,צ"),
            ("I'd", "ן,ג"),
            ("I'll", "ן,ךך"),
            ("I've", "ן,הק"),
            ("I'm!", "ן,צ1"),
        ] {
            let keys: Vec<_> = english
                .chars()
                .zip(hebrew.chars())
                .map(|(en, he)| {
                    (
                        en.to_ascii_lowercase(),
                        he,
                        en.is_ascii_uppercase() || en == '!',
                    )
                })
                .collect();
            for layout_only in [false, true] {
                let switches = std::cell::Cell::new(0);
                let correct = |current, accepted| {
                    check_and_correct(
                        &keys,
                        |k| Some(k.0),
                        |k| Some(k.1),
                        |k| k.2,
                        Run::default(),
                        en_dict(),
                        he_dict(),
                        Some(current),
                        layout_only,
                        |lang| {
                            switches.set(switches.get() + 1);
                            assert_eq!(lang, Language::English);
                            if accepted {
                                crate::layout::LayoutSwitch::Switched
                            } else {
                                crate::layout::LayoutSwitch::Failed
                            }
                        },
                    )
                };
                let outcome = correct(Language::Hebrew, true);
                assert_eq!(
                    outcome.fix,
                    Some(Fix::Layout {
                        start: 0,
                        text: english.into(),
                        lang: Language::English
                    }),
                    "{english}"
                );
                assert_eq!(outcome.rule, Some("layout"));
                assert_eq!(switches.get(), 1);
                assert!(
                    correct(Language::English, true).fix.is_none(),
                    "preserve {english}"
                );
                assert_eq!(switches.get(), 1, "already-English text needs no switch");
                assert!(
                    correct(Language::Hebrew, false).fix.is_none(),
                    "refused switch must not erase {hebrew}"
                );
                assert_eq!(switches.get(), 2);
            }
        }
    }

    #[test]
    fn an_already_live_target_layout_still_rewrites_the_visible_word() {
        for (english, hebrew, current, expected, composed) in [
            ("hello", "יקךךם", Language::Hebrew, "hello", false),
            ("akuo", "שלום", Language::English, "שלום", false),
            ("recieve", "רקבןקהק", Language::Hebrew, "receive", true),
        ] {
            let keys: Vec<_> = english.chars().zip(hebrew.chars()).collect();
            for switched in [
                crate::layout::LayoutSwitch::AlreadyThere,
                crate::layout::LayoutSwitch::Switched,
                crate::layout::LayoutSwitch::Failed,
            ] {
                let calls = std::cell::Cell::new(0);
                let outcome = check_and_correct(
                    &keys,
                    |key| Some(key.0),
                    |key| Some(key.1),
                    |_| false,
                    Run::default(),
                    en_dict(),
                    he_dict(),
                    Some(current),
                    false,
                    |lang| {
                        calls.set(calls.get() + 1);
                        assert_eq!(lang, current.other());
                        switched
                    },
                );
                assert_eq!(calls.get(), 1);
                if switched.ready() {
                    let fix = outcome.fix.expect("a ready layout must allow rewriting");
                    let (text, lang) = match fix {
                        Fix::Layout { text, lang, .. } if !composed => (text, lang),
                        Fix::LayoutSpelling { text, lang } if composed => (text, lang),
                        other => panic!("unexpected operation for {english}: {other:?}"),
                    };
                    assert_eq!(text, expected);
                    assert_eq!(lang, current.other());
                    assert!(outcome.rule.is_some());
                } else {
                    assert!(outcome.fix.is_none());
                    assert!(outcome.rule.is_none());
                }
            }
        }
    }

    #[test]
    fn prefixed_layout_targets_need_common_long_stems_and_preserve_real_words() {
        let en = dict(&["hello"]);
        let he = dict(&["מחשב", "שלום", "בית"]);
        let ranks = freq(&[("מחשב", 100), ("שלום", FREQ_COMMON_MAX + 1), ("בית", 50)]);
        assert!(valid_target(
            "למחשב",
            Language::Hebrew,
            en,
            he,
            nofreq(),
            ranks
        ));
        assert!(!valid_target(
            "לשלום",
            Language::Hebrew,
            en,
            he,
            nofreq(),
            ranks
        ));
        assert!(!valid_target(
            "לבית",
            Language::Hebrew,
            en,
            he,
            nofreq(),
            ranks
        ));
        assert!(!valid_target(
            "למחשב",
            Language::Hebrew,
            en,
            he,
            nofreq(),
            nofreq()
        ));
        assert_eq!(
            decide_known(
                "knjac",
                "למחשב",
                Language::English,
                Run::default(),
                en,
                he,
                nofreq(),
                ranks
            ),
            Some(Language::Hebrew)
        );
        assert_eq!(
            decide_unknown("knjac", "למחשב", Run::default(), en, he, nofreq(), ranks),
            Some(Language::Hebrew)
        );
        assert_eq!(
            decide_known(
                "hello",
                "למחשב",
                Language::English,
                Run::default(),
                en,
                he,
                nofreq(),
                ranks
            ),
            None
        );
    }

    #[test]
    fn correction_accuracy_corpus() {
        accuracy_corpus(
            "regression",
            include_str!("../../tests/data/corrections.tsv"),
            "",
            false,
        );
    }

    #[test]
    fn preferred_modes_preserve_precision_on_regression_corpus() {
        const CHILD: &str = "RECAST_PREFERENCE_CORPUS_CHILD";
        if let Ok(value) = std::env::var(CHILD) {
            let preference = LanguagePreference::parse(&value).unwrap();
            Config::update_live(|config| config.language_preference = preference);
            accuracy_corpus(
                preference.label(),
                include_str!("../../tests/data/corrections.tsv"),
                "",
                true,
            );
            return;
        }
        // Each mode needs its own process: runtime settings are shared by tests.
        for preference in [LanguagePreference::English, LanguagePreference::Hebrew] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "dictionary::tests::preferred_modes_preserve_precision_on_regression_corpus",
                    "--nocapture",
                ])
                .env(CHILD, preference.value())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(
                result.status.success(),
                "{stderr}\n{}",
                String::from_utf8_lossy(&result.stdout)
            );
            for line in stderr
                .lines()
                .filter(|line| line.starts_with("Accuracy (") || line.starts_with("Precision:"))
            {
                eprintln!("{line}");
            }
        }
    }

    #[test]
    fn bilingual_spelling_keeps_rejected_candidates_and_word_boundaries() {
        let assessment = |score: f32, accepted: bool| crate::spell::Assessment {
            correction: accepted.then(|| "candidate".into()),
            lead: if accepted { 4.0 } else { 0.0 },
            details: String::new(),
            best: Some(crate::spell::Candidate {
                text: "candidate".into(),
                score,
                cost: 100,
                rank: 100,
            }),
            abstain: None,
        };
        let mut english = assessment(120.0, true);
        english.lead = 16.0;
        assert_eq!(
            spelling_lead(
                Language::English,
                Language::English,
                &english,
                &assessment(50.0, true),
                0,
                None
            ),
            4.0,
            "a barely accepted bilingual margin limits an otherwise strong local winner",
        );
        let mut details = String::new();
        assert_eq!(
            spelling_language(
                Language::Hebrew,
                &english,
                &assessment(140.0, false),
                0,
                None,
                &mut details
            ),
            None
        );
        assert!(details.contains("vetoed a layout switch"));
        assert_eq!(
            spelling_language(
                Language::Hebrew,
                &english,
                &assessment(350.0, false),
                0,
                None,
                &mut details
            ),
            Some(Language::English)
        );
        assert_eq!(
            spelling_language(
                Language::Hebrew,
                &english,
                &assessment(350.0, false),
                2,
                None,
                &mut details
            ),
            None,
            "punctuation in the alternate reading must not hide source letter keys"
        );
        assert_eq!(
            spelling_language(
                Language::Hebrew,
                &english,
                &assessment(140.0, false),
                0,
                Some(Language::English),
                &mut details
            ),
            Some(Language::English)
        );
        assert_eq!(
            spelling_language(
                Language::Hebrew,
                &assessment(60.0, true),
                &assessment(150.0, true),
                0,
                None,
                &mut details
            ),
            None,
            "a tie between languages is not an accepted repair"
        );
        assert_eq!(
            spelling_language(
                Language::English,
                &assessment(140.0, false),
                &assessment(120.0, true),
                0,
                None,
                &mut details
            ),
            None,
            "the ambiguity rule is symmetric"
        );
    }

    #[test]
    fn spelling_trust_preserves_permissive_layout_dictionary_membership() {
        let en = dict(&["enviroment", "environment", "calender"]);
        assert!(valid_strict("enviroment", Language::English, en, dict(&[])));
        for word in ["environment", "calender"] {
            assert!(valid_strict(word, Language::English, en, dict(&[])));
        }
        let check = |layout_only| {
            plan_option(
                Reading::of("enviroment"),
                Reading::of("קמהןרםצקמא"),
                &[],
                &[],
                Some(Language::Hebrew),
                Run::default(),
                Case::Lower,
                en,
                dict(&[]),
                freq(&[("environment", 3_000)]),
                nofreq(),
                layout_only,
                None,
                &mut String::new(),
                &mut true,
            )
        };
        assert_eq!(
            check(true),
            Some(Plan::Switch {
                lang: Language::English,
                start: 0
            })
        );
        assert_eq!(
            check(false),
            Some(Plan::SwitchAndSpell {
                lang: Language::English,
                text: "environment".into()
            })
        );
    }

    #[test]
    fn independent_correction_evaluation() {
        accuracy_corpus(
            "independent",
            include_str!("../../tests/data/evaluation.tsv"),
            include_str!("../../tests/data/evaluation_updates.tsv"),
            false,
        );
    }

    fn accuracy_corpus(name: &str, corpus: &str, baseline_updates: &str, allow_abstentions: bool) {
        // Frozen inputs and desired outputs never change when a fix lands.
        // Reviewed baseline changes are explicit, exact, and fail if stale.
        let mut updates = std::collections::BTreeMap::new();
        for row in baseline_updates
            .lines()
            .filter(|row| !row.is_empty() && !row.starts_with('#'))
        {
            let fields: Vec<_> = row.splitn(4, '\t').collect();
            assert_eq!(
                fields.len(),
                4,
                "baseline updates need line, old, new, reason"
            );
            assert!(
                !fields[3].is_empty(),
                "a baseline update needs a review reason"
            );
            let line: usize = fields[0].parse().expect("baseline update line number");
            assert!(
                updates.insert(line, (fields[1], fields[2])).is_none(),
                "duplicate update for line {line}"
            );
        }
        // Exercise the planner with explicit layouts: this check never switches
        // the OS keyboard or depends on whichever layout the developer uses.
        let mut unchanged = 0;
        let mut wanted = 0;
        let mut unwanted = Vec::new();
        let mut missed = Vec::new();
        let mut wrong = Vec::new();
        let mut regressions = Vec::new();
        let mut history = History::default();
        let mut phrase = crate::complete::PhraseContext::default();
        let mut sequence = "";
        let mut previous_mode = false;
        for (line, row) in corpus.lines().enumerate() {
            if row.is_empty() || row.starts_with('#') {
                continue;
            }
            let fields: Vec<_> = row.split('\t').collect();
            assert!(
                matches!(fields.len(), 4 | 5 | 7),
                "corpus line {} needs four columns, optionally baseline, sequence and mode",
                line + 1
            );
            let current = match fields[0] {
                "en" => Language::English,
                "he" => Language::Hebrew,
                other => panic!("invalid layout {other}"),
            };
            let (en_text, he_text, expected) = (fields[1], fields[2], fields[3]);
            let next_sequence = fields.get(5).copied().unwrap_or("");
            let layout_only = match fields.get(6).copied().unwrap_or("full") {
                "full" => false,
                "layout-only" => true,
                other => panic!("invalid corpus application mode {other}"),
            };
            // Each named sequence models one text field. Changing the field or
            // app mode clears context, just as the shared engine does.
            if next_sequence.is_empty() || next_sequence != sequence || layout_only != previous_mode
            {
                history.clear();
                phrase.clear();
            }
            sequence = next_sequence;
            previous_mode = layout_only;
            let before = if current == Language::English {
                en_text
            } else {
                he_text
            };
            assert_eq!(
                en_text.chars().count(),
                he_text.chars().count(),
                "corpus line {} has mismatched key counts",
                line + 1
            );
            let keys: Vec<_> = en_text
                .chars()
                .zip(he_text.chars())
                .map(|(en, he)| {
                    (
                        en.to_ascii_lowercase(),
                        he,
                        en.is_ascii_uppercase() || "~!@#$%^&*()_+{}|:\"<>?".contains(en),
                    )
                })
                .collect();
            let result = check_and_correct_in_context(
                &keys,
                |k| Some(k.0),
                |k| Some(k.1),
                |k| k.2,
                history.run(),
                en_dict(),
                he_dict(),
                Some(current),
                layout_only,
                Some(&phrase),
                |_| crate::layout::LayoutSwitch::Switched,
            );
            assert_eq!(
                result.rule.is_some(),
                result.fix.is_some(),
                "corpus line {} must tag exactly the applied corrections",
                line + 1
            );
            if let Some(lang) = result.lang {
                history.push(lang);
            }
            let after = match result.fix {
                None => before.to_string(),
                Some(
                    Fix::Layout { text, start: 0, .. }
                    | Fix::Spelling { text, .. }
                    | Fix::LayoutSpelling { text, .. }
                    | Fix::Suffix { text, .. },
                ) => text,
                Some(Fix::Layout { start, text, .. }) => {
                    before.chars().take(start).collect::<String>() + &text
                }
            };
            if layout_only {
                phrase.clear();
            } else {
                phrase.observe(&after, false);
            }
            let detail = format!(
                "line {}: {before:?} -> {after:?}; expected {expected:?}",
                line + 1
            );
            // Desired results still count toward accuracy. A documented existing
            // failure gets an exact baseline so new damage cannot hide in a budget.
            let mut baseline = fields
                .get(4)
                .copied()
                .filter(|s| !s.is_empty())
                .unwrap_or(expected);
            if let Some((old, new)) = updates.remove(&(line + 1)) {
                assert_eq!(old, baseline, "stale baseline update for line {}", line + 1);
                assert_ne!(old, new, "a baseline update must change behavior");
                assert!(new == expected || (old != before && new == before), "baseline updates may only resolve errors or replace a wrong correction with abstention");
                baseline = new;
            }
            if after != baseline {
                regressions.push(format!(
                    "{detail}; baseline {baseline:?} (review baseline if fixed)\n{}",
                    result.details
                ));
            }
            if expected == before {
                unchanged += 1;
                if after != before {
                    unwanted.push(detail);
                }
            } else {
                wanted += 1;
                if after == before {
                    missed.push(detail);
                } else if after != expected {
                    wrong.push(detail);
                }
            }
        }
        assert!(
            updates.is_empty(),
            "baseline updates referenced missing corpus rows: {updates:?}"
        );
        assert!(
            unchanged > 0 && wanted > 0,
            "the corpus must test both protection and correction"
        );
        eprintln!(
            "Accuracy ({name}): unwanted {}/{unchanged}; missed {}/{wanted}; wrong {}/{wanted}",
            unwanted.len(),
            missed.len(),
            wrong.len()
        );
        eprintln!("unwanted changes: {unwanted:#?}\nmissed corrections: {missed:#?}\nwrong corrections: {wrong:#?}");
        let correct = wanted - missed.len() - wrong.len();
        let applied = correct + wrong.len() + unwanted.len();
        eprintln!(
            "Precision: {:.1}%; recall: {:.1}%; unwanted change rate: {:.1}%",
            100.0 * correct as f64 / applied.max(1) as f64,
            100.0 * correct as f64 / wanted as f64,
            100.0 * unwanted.len() as f64 / unchanged as f64
        );
        if allow_abstentions {
            assert!(
                unwanted.is_empty() && wrong.is_empty(),
                "a language preference must preserve precision: {regressions:#?}"
            );
        } else {
            assert!(
                regressions.is_empty(),
                "accuracy regressions or resolved baselines: {regressions:#?}"
            );
        }
    }

    #[test]
    fn binary_search_finds_every_entry_and_nothing_else() {
        // The lookup walks back from an arbitrary probe byte to a line start,
        // so exercise it against a list long enough to need several probes.
        let words = [
            "a", "aa", "ab", "abc", "b", "hello", "helot", "zebra", "שלום",
        ];
        let d = dict(&words);
        for w in words {
            assert!(d.contains(w), "{w}");
        }
        for w in ["", "aaa", "abcd", "he", "hellp", "zebras", "שלו", "~"] {
            assert!(!d.contains(w), "{w}");
        }
        // Ranks come back with their entry, including the last line (no
        // trailing newline in the blob).
        let f = freq(&[("hello", 500), ("a", 0), ("zebra", 12_345)]);
        assert_eq!(f.rank("a"), Some(0));
        assert_eq!(f.rank("hello"), Some(500));
        assert_eq!(f.rank("zebra"), Some(12_345));
        assert_eq!(f.rank("hell"), None);
        assert_eq!(Freq::EMPTY.rank("hello"), None);
    }

    #[test]
    fn prefix_scan_yields_exactly_the_matching_run() {
        // The range query the speller and the completer are both built on: it
        // has to start at the first match (not the first line that merely sorts
        // after the prefix) and stop at the first non-match.
        let f = freq(&[
            ("a", 0),
            ("hell", 4),
            ("hello", 1),
            ("help", 2),
            ("helot", 3),
            ("zebra", 5),
        ]);
        let collect = |prefix: &str| {
            let mut out: Vec<(String, u32)> = Vec::new();
            f.for_each_with_prefix(prefix, |w, r| out.push((w.to_string(), r)));
            out
        };
        assert_eq!(
            collect("hel"),
            vec![
                ("hell".to_string(), 4),
                ("hello".to_string(), 1),
                ("helot".to_string(), 3),
                ("help".to_string(), 2),
            ]
        );
        assert_eq!(collect("zebra"), vec![("zebra".to_string(), 5)]);
        assert!(collect("q").is_empty(), "no match anywhere in the middle");
        assert!(collect("zz").is_empty(), "no match past the end");
        assert_eq!(collect("").len(), 6, "an empty prefix matches everything");
        // The same query over the real 50k-entry blob.
        let mut seen = 0usize;
        en_freq().for_each_with_prefix("keyboa", |w, _| {
            assert!(w.starts_with("keyboa"), "{w}");
            seen += 1;
        });
        assert!(seen > 0, "the real list has words starting with 'keyboa'");
    }

    #[test]
    fn embedded_lists_are_sorted_and_searchable() {
        // Guards the build-script contract: a blob that came out unsorted would
        // make every lookup silently unreliable.
        for blob in [en_dict().blob, he_dict().blob] {
            assert!(blob.lines().is_sorted(), "dictionary blob not sorted");
        }
        assert!(en_dict().contains("hello"));
        assert!(en_dict().contains("dont")); // the folded variant of "don't"
        for word in [
            "website",
            "cellphone",
            "texting",
            "smartphone",
            "podcast",
            "username",
        ] {
            assert!(en_dict().contains(word), "missing imported word: {word}");
        }
        assert!(!en_dict().contains("chffffff")); // subtitle noise is not a word
        assert!(!en_dict().contains("zzzqqq"));
        assert!(he_dict().contains("שלום"));
        assert!(en_freq().rank("the").is_some());
        assert!(he_freq().rank("את").is_some());
    }

    // English word "gv" -> these are illustrative ASCII stand-ins; the real
    // tests below use actual Hebrew text so the prefix logic is exercised.
    #[test]
    fn real_word_in_current_layout_is_left_alone() {
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        // Typing "hello" while in English layout: do nothing.
        assert_eq!(
            decide_known(
                "hello",
                "ימךךם",
                Language::English,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
        // Typing "שלום" while in Hebrew layout: do nothing.
        assert_eq!(
            decide_known(
                "akuo",
                "שלום",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
    }

    #[test]
    fn wrong_layout_switches_to_other() {
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        // In Hebrew layout but the keys spell "hello" in English -> switch EN.
        assert_eq!(
            decide_known(
                "hello",
                "ימךךם",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            Some(Language::English)
        );
        // In English layout but the keys spell "שלום" in Hebrew -> switch HE.
        assert_eq!(
            decide_known(
                "akuo",
                "שלום",
                Language::English,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            Some(Language::Hebrew)
        );
    }

    #[test]
    fn prefixed_hebrew_is_not_mangled() {
        // "שלום" is in the dict; "ושלום" not, but matches via one‑letter prefix.
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        assert_eq!(
            decide_known(
                "uakuo",
                "ושלום",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
    }

    #[test]
    fn unlisted_hebrew_prefixes_trigger_only_with_a_ranked_stem() {
        let en = dict(&["hello"]);
        let he = dict(&["מקלדת"]);
        for (english, hebrew) in [("cneks,", "במקלדת"), ("ucneks,", "ובמקלדת")] {
            assert!(!he.contains(hebrew));
            assert_eq!(
                decide_known(
                    english,
                    hebrew,
                    Language::English,
                    Run::default(),
                    en,
                    he,
                    nofreq(),
                    freq(&[("מקלדת", 65_000)])
                ),
                Some(Language::Hebrew)
            );
            for he_freq in [nofreq(), freq(&[("מקלדת", 75_001)])] {
                assert_eq!(
                    decide_known(
                        english,
                        hebrew,
                        Language::English,
                        Run::default(),
                        en,
                        he,
                        nofreq(),
                        he_freq
                    ),
                    None
                );
            }
            assert_eq!(
                decide_known(
                    english,
                    hebrew,
                    Language::English,
                    Run::default(),
                    en,
                    he,
                    freq(&[(english, 100)]),
                    freq(&[("מקלדת", 32_000)])
                ),
                None
            );
        }
    }

    #[test]
    fn every_supported_prefix_considers_all_ranked_hebrew_stems() {
        let singles: Vec<_> = HE_PREFIXES.iter().map(char::to_string).collect();
        for prefix in singles
            .iter()
            .map(String::as_str)
            .chain(HE_PREFIX_PAIRS.iter().copied())
            .chain(HE_PREFIX_TRIPLES.iter().copied())
            .chain(HE_PREFIX_QUADS.iter().copied())
        {
            let word = format!("{prefix}מקלדת");
            let stems: Vec<_> = hebrew_prefix_splits(&word).map(|(_, stem)| stem).collect();
            let d = Dict::of(&stems);
            let entries: Vec<_> = stems
                .iter()
                .map(|&stem| (stem, if stem == "מקלדת" { 500 } else { 70_000 }))
                .collect();
            for f in [Freq::of(&entries), Freq::of(&[("מקלדת", 500)])] {
                assert_eq!(ranked_hebrew_stem(&word, d, f, 3), Some(("מקלדת", 500)));
                assert!(valid_loose(&word, Language::Hebrew, Dict::new(""), d));
                let physical = crate::keymap::convert_selection(&word);
                assert_eq!(
                    decide_known(
                        &physical,
                        &word,
                        Language::English,
                        Run::default(),
                        Dict::new(""),
                        d,
                        Freq::EMPTY,
                        f
                    ),
                    Some(Language::Hebrew),
                    "missed {word}"
                );
                assert_eq!(
                    decide_known(
                        &physical,
                        &word,
                        Language::English,
                        Run::default(),
                        Dict::of(&[&physical]),
                        d,
                        Freq::EMPTY,
                        f
                    ),
                    None,
                    "lost the current-word guard for {word}"
                );
            }
        }
        assert_eq!(
            ranked_hebrew_stem(
                "הבמקלדת",
                Dict::of(&["מקלדת"]),
                Freq::of(&[("מקלדת", 500)]),
                3
            ),
            None
        );
    }

    #[test]
    fn sampled_productive_forms_do_not_stop_at_unranked_shallow_stems() {
        let d = he_dict();
        let f = he_freq();
        let mut stems = Vec::new();
        f.for_each_with_prefix("", |word, rank| {
            if rank <= INFERRED_STEM_MAX_RANK
                && word.chars().count() >= 3
                && word.chars().all(|c| ('א'..='ת').contains(&c))
                && d.contains(word)
            {
                stems.push(word.to_owned());
            }
        });
        let mut checked = 0;
        for stem in stems.iter().step_by(97) {
            for prefix in HE_PREFIX_PAIRS
                .iter()
                .chain(HE_PREFIX_TRIPLES)
                .chain(HE_PREFIX_QUADS)
            {
                let word = format!("{prefix}{stem}");
                if d.contains(&word)
                    || hebrew_stem(&word, d).is_none_or(|first| {
                        f.rank(first)
                            .is_some_and(|rank| rank <= INFERRED_STEM_MAX_RANK)
                    })
                {
                    continue;
                }
                let physical = crate::keymap::convert_selection(&word);
                if en_dict().contains(&physical)
                    || en_freq()
                        .rank(&physical)
                        .is_some_and(|rank| rank <= INFERRED_STEM_MAX_RANK)
                {
                    continue;
                }
                assert_eq!(
                    decide_known(
                        &physical,
                        &word,
                        Language::English,
                        Run::default(),
                        en_dict(),
                        d,
                        en_freq(),
                        f
                    ),
                    Some(Language::Hebrew),
                    "missed ranked stem {stem} in {word}"
                );
                checked += 1;
            }
        }
        assert!(checked >= 200, "only {checked} masked-stem forms exercised");
        eprintln!("Hebrew stem coverage: {checked} sampled previously masked forms recovered.");
    }

    #[test]
    fn fun_word_mistyped_in_hebrew_switches() {
        let en = dict(&["fun"]);
        let he = dict(&[]);
        // Hebrew reading = "כום"
        assert_eq!(
            decide_known(
                "fun",
                "כום",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                freq(&[("fun", 400)]),
                nofreq()
            ),
            Some(Language::English)
        );
    }

    #[test]
    fn very_word_mistyped_in_hebrew_switches() {
        let en = dict(&["very"]);
        let he = dict(&[]);
        // Hebrew reading = "הקרט"
        assert_eq!(
            decide_known(
                "very",
                "הקרט",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            Some(Language::English)
        );
    }

    #[test]
    fn a_prefixed_hebrew_form_only_loses_to_a_common_english_word() {
        // "ושלום" is a real Hebrew word the dictionary only knows through the
        // prefix rule, and the same keys spell a real English word. The English
        // reading is a strict dictionary hit and the Hebrew one is inferred, so
        // English is the better-evidenced reading — but not by enough to rewrite
        // a Hebrew word on its own.
        let en = dict(&["uakuo"]);
        let he = dict(&["שלום"]);
        // Nothing known about how common the English word is: leave it alone.
        assert_eq!(
            decide_known(
                "uakuo",
                "ושלום",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
        // A genuinely common English word does win.
        let en_f = freq(&[("uakuo", 300)]);
        assert_eq!(
            decide_known(
                "uakuo",
                "ושלום",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                en_f,
                nofreq()
            ),
            Some(Language::English)
        );
        // And a rare one does not, however real it is.
        let rare = freq(&[("uakuo", 30_000)]);
        assert_eq!(
            decide_known(
                "uakuo",
                "ושלום",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                rare,
                nofreq()
            ),
            None
        );
        // A run of English words is the other way to pay for it: the same rare
        // word, arriving in the middle of English text.
        let run = Run {
            lang: Some(Language::English),
            len: 3,
        };
        assert_eq!(
            decide_known(
                "uakuo",
                "ושלום",
                Language::Hebrew,
                run,
                en,
                he,
                rare,
                nofreq()
            ),
            None,
            "30000 is past even the run-relaxed FREQ_COMMON_MAX_RUN"
        );
        let middling = freq(&[("uakuo", 9_000)]);
        assert_eq!(
            decide_known(
                "uakuo",
                "ושלום",
                Language::Hebrew,
                run,
                en,
                he,
                middling,
                nofreq()
            ),
            Some(Language::English)
        );
        assert_eq!(
            decide_known(
                "uakuo",
                "ושלום",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                middling,
                nofreq()
            ),
            None,
            "the same word without the run behind it is not enough"
        );
    }

    #[test]
    fn an_unprefixed_hebrew_collision_still_switches() {
        // The softening above is only about the *inferred* prefix match. A key
        // sequence the Hebrew dictionary does not recognise at all, prefix rule
        // included, is still a plain wrong-layout mistype.
        let en = dict(&["uakuo"]);
        let he = dict(&["שלום"]);
        assert_eq!(
            decide_known(
                "uakuo",
                "זזזזז",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            Some(Language::English)
        );
    }

    #[test]
    fn short_gibberish_never_switches() {
        // Short sequence that is a word in NEITHER dict must not trigger a
        // switch, regardless of the short-word config.
        let en = dict(&[]);
        let he = dict(&[]);
        assert_eq!(
            decide_known(
                "xkc",
                "סלב",
                Language::English,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
        assert_eq!(
            decide_unknown("xkc", "סלב", Run::default(), en, he, nofreq(), nofreq()),
            None
        );
    }

    #[test]
    fn every_one_character_token_skips_automatic_correction() {
        // A one-character token can have a dictionary reading in the other
        // layout, but it is too ambiguous to rewrite. Exercise each direction
        // of the layout decision without giving either character special status.
        assert_eq!(
            plan_for(
                "r",
                "ה",
                Some(Language::Hebrew),
                dict(&["r"]),
                dict(&[]),
                nofreq(),
            ),
            None
        );
        assert_eq!(
            plan_for(
                "r",
                "ה",
                Some(Language::English),
                dict(&[]),
                dict(&["ה"]),
                nofreq(),
            ),
            None
        );
    }

    #[test]
    fn unknown_layout_switches_only_on_one_sided_match() {
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        assert_eq!(
            decide_unknown("hello", "ימךךם", Run::default(), en, he, nofreq(), nofreq()),
            Some(Language::English)
        );
        assert_eq!(
            decide_unknown("akuo", "שלום", Run::default(), en, he, nofreq(), nofreq()),
            Some(Language::Hebrew)
        );
        // In neither dict → no switch.
        assert_eq!(
            decide_unknown("qqqq", "ננננ", Run::default(), en, he, nofreq(), nofreq()),
            None
        );
    }

    #[test]
    fn ambiguous_homograph_never_switches() {
        // Keys valid as a word in BOTH layouts: do not switch, preserve user intent.
        let en = dict(&["go"]);
        let he = dict(&["עט"]); // whatever the keys read as in Hebrew
        assert_eq!(
            decide_known(
                "go",
                "עט",
                Language::English,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
        assert_eq!(
            decide_known(
                "go",
                "עט",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
    }

    #[test]
    fn short_homographs_need_a_very_common_target_or_an_established_run() {
        for (english, hebrew, current) in [
            ("burt", "נורא", Language::English),
            ("crts", "בראד", Language::English),
            ("rh", "רי", Language::English),
            ("bar", "נשר", Language::Hebrew),
        ] {
            let other = current.other();
            let decide = |len| {
                decide_known(
                    english,
                    hebrew,
                    current,
                    Run {
                        lang: Some(other),
                        len,
                    },
                    en_dict(),
                    he_dict(),
                    en_freq(),
                    he_freq(),
                )
            };
            assert_eq!(decide(0), None, "{english} / {hebrew}");
            assert_eq!(decide(1), None, "{english} / {hebrew}");
            assert_eq!(decide(RUN_MIN), Some(other), "{english} / {hebrew}");
        }
    }

    #[test]
    fn homograph_switches_to_far_more_common_reading() {
        // Both readings are real words. In Hebrew layout, but the current
        // reading ("עט") is rare/unranked while the English reading ("go") is a
        // top-500 word, so the frequency tie-break switches to English.
        let en = dict(&["go"]);
        let he = dict(&["עט"]);
        let en_f = freq(&[("go", 30)]); // very common
        let he_f = nofreq(); // "עט" absent from the top-N list
        assert_eq!(
            decide_known(
                "go",
                "עט",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                en_f,
                he_f
            ),
            Some(Language::English)
        );
    }

    #[test]
    fn broader_layout_reach_still_requires_strong_evidence() {
        let en = dict(&["keyboard"]);
        let he = dict(&["עט", "מקלדת", "מחשב"]);
        let english = freq(&[("keyboard", 4_500)]);
        let hebrew = freq(&[("עט", 25_000), ("מקלדת", 100), ("מחשב", 50_000)]);
        assert!(!too_short_to_trigger(
            "עט",
            Language::Hebrew,
            true,
            english,
            hebrew
        ));
        assert!(too_short_to_trigger(
            "עט",
            Language::Hebrew,
            false,
            english,
            hebrew
        ));
        assert_eq!(
            decide_known(
                "keyboard",
                "מחשב",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                english,
                hebrew
            ),
            Some(Language::English)
        );
        assert_eq!(
            decide_known(
                "keyboard",
                "מקלדת",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                english,
                hebrew
            ),
            None
        );
        assert_eq!(
            decide_known(
                "ufavneks,",
                "וכשהמקלדת",
                Language::English,
                Run::default(),
                en,
                he,
                english,
                hebrew
            ),
            Some(Language::Hebrew)
        );
    }

    #[test]
    fn homograph_keeps_current_when_both_common() {
        // Both readings are common words → no decisive winner, keep current.
        let en = dict(&["go"]);
        let he = dict(&["עט"]);
        let en_f = freq(&[("go", 30)]);
        let he_f = freq(&[("עט", 40)]); // comparably common, within the factor
        assert_eq!(
            decide_known(
                "go",
                "עט",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                en_f,
                he_f
            ),
            None
        );
    }

    /// Run the planner on an already-folded pair of readings. The offset tables
    /// only matter to suffix preference checks, so whole-word tests can pass
    /// empty ones.
    fn plan_for(
        en_text: &str,
        he_text: &str,
        current: Option<Language>,
        en: Dict,
        he: Dict,
        en_f: Freq,
    ) -> Option<Plan> {
        plan_cased(en_text, he_text, current, Case::Lower, en, he, en_f)
    }

    fn plan_cased(
        en_text: &str,
        he_text: &str,
        current: Option<Language>,
        case: Case,
        en: Dict,
        he: Dict,
        en_f: Freq,
    ) -> Option<Plan> {
        plan_option(
            Reading::of(en_text),
            Reading::of(he_text),
            &[],
            &[],
            current,
            Run::default(),
            case,
            en,
            he,
            en_f,
            nofreq(),
            false,
            None,
            &mut String::new(),
            &mut true,
        )
    }

    #[test]
    fn learned_pairs_keep_layout_and_spelling_separate() {
        for spelling_disabled in [false, true] {
            assert_eq!(
                learned_plan(
                    "שלום",
                    "akuo",
                    "שלום",
                    Some(Language::English),
                    spelling_disabled
                ),
                Some(Plan::Switch {
                    lang: Language::Hebrew,
                    start: 0
                })
            );
            assert_eq!(
                learned_plan(
                    "hello",
                    "hello",
                    "יקךךם",
                    Some(Language::Hebrew),
                    spelling_disabled
                ),
                Some(Plan::Switch {
                    lang: Language::English,
                    start: 0
                })
            );
            assert_eq!(
                learned_plan("hello", "hello", "יקךךם", None, spelling_disabled),
                None
            );
        }
        assert_eq!(
            learned_plan("שלום", "akuf", "שלומ", Some(Language::Hebrew), false),
            Some(Plan::HebrewSpell {
                text: "שלום".into()
            })
        );
        assert_eq!(
            learned_plan("שלום", "akuf", "שלומ", Some(Language::Hebrew), true),
            None
        );
        assert_eq!(
            learned_plan("שלום", "unknown", "לאמוכר", Some(Language::English), false),
            Some(Plan::SwitchAndSpell {
                lang: Language::Hebrew,
                text: "שלום".into()
            })
        );
    }

    #[test]
    fn disabled_automatic_spelling_blocks_learned_spelling_but_keeps_layout_correction() {
        const CHILD: &str = "RECAST_LEARNED_SPELL_SETTINGS_TEST";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "dictionary::tests::disabled_automatic_spelling_blocks_learned_spelling_but_keeps_layout_correction",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }

        Config::update_live(|config| {
            *config = Config::default();
            config.personal_enabled = true;
        });
        crate::personal::record_explicit_confusion("watre", "water");
        let check = |case| {
            plan_cased(
                "watre",
                "שקשרק",
                Some(Language::English),
                case,
                dict(&["water"]),
                dict(&[]),
                nofreq(),
            )
        };
        assert_eq!(
            check(Case::Lower),
            Some(Plan::Spell {
                text: "water".into()
            })
        );
        assert_eq!(check(Case::Upper), None);
        assert_eq!(check(Case::Mixed), None);
        Config::update_live(|config| config.spell_enabled = false);
        assert_eq!(check(Case::Lower), None);
        // Neither reading is in these dictionaries. Only a personal pair can
        // supply a switch, and the app's privacy setting takes priority.
        crate::personal::record_explicit_confusion("akuo", "שלום");
        let learned_switch = |layout_only| {
            plan_option(
                Reading::of("akuo"),
                Reading::of("שלום"),
                &[],
                &[],
                Some(Language::English),
                Run::default(),
                Case::Lower,
                dict(&[]),
                dict(&[]),
                nofreq(),
                nofreq(),
                layout_only,
                None,
                &mut String::new(),
                &mut true,
            )
        };
        assert!(matches!(learned_switch(false), Some(Plan::Switch { .. })));
        assert_eq!(learned_switch(true), None);
        Config::update_live(|config| {
            config.spell_enabled = true;
            config.spell_max_dist = 0;
        });
        assert_eq!(check(Case::Lower), None);
        assert_eq!(
            plan_for(
                "akuo",
                "שלום",
                Some(Language::English),
                dict(&[]),
                dict(&["שלום"]),
                nofreq(),
            ),
            Some(Plan::Switch {
                lang: Language::Hebrew,
                start: 0,
            })
        );
    }

    #[test]
    fn hebrew_spelling_obeys_layout_only_and_unknown_layout_guards() {
        for (current, layout_only, expected) in [
            (
                Some(Language::Hebrew),
                false,
                Some(Plan::HebrewSpell {
                    text: "שלום".into(),
                }),
            ),
            (Some(Language::Hebrew), true, None),
            (None, false, None),
        ] {
            assert_eq!(
                plan_option(
                    Reading::new("akuf,", 4),
                    Reading::new("שלומ,", "שלומ".len()),
                    &[],
                    &[],
                    current,
                    Run::default(),
                    Case::Lower,
                    dict(&[]),
                    dict(&["שלום"]),
                    nofreq(),
                    freq(&[("שלום", 10)]),
                    layout_only,
                    None,
                    &mut String::new(),
                    &mut true,
                ),
                expected
            );
        }
    }

    #[test]
    fn combined_hebrew_repair_keeps_source_guards_and_punctuation() {
        let check = |en, en_f, current, case, layout_only| {
            plan_option(
                Reading::new("akuf.", 4),
                Reading::of("שלומץ"),
                &[],
                &[],
                current,
                Run::default(),
                case,
                en,
                dict(&["שלום"]),
                en_f,
                freq(&[("שלום", 10)]),
                layout_only,
                None,
                &mut String::new(),
                &mut true,
            )
        };
        assert_eq!(
            check(
                dict(&[]),
                nofreq(),
                Some(Language::English),
                Case::Lower,
                false
            ),
            Some(Plan::SwitchAndSpell {
                lang: Language::Hebrew,
                text: "שלום".into()
            })
        );
        for (en, en_f, current, case, layout_only) in [
            (
                dict(&["akuf"]),
                nofreq(),
                Some(Language::English),
                Case::Lower,
                false,
            ),
            (
                dict(&[]),
                freq(&[("akuf", 100)]),
                Some(Language::English),
                Case::Lower,
                false,
            ),
            (
                dict(&[]),
                nofreq(),
                Some(Language::English),
                Case::Upper,
                false,
            ),
            (
                dict(&[]),
                nofreq(),
                Some(Language::English),
                Case::Lower,
                true,
            ),
            (dict(&[]), nofreq(), None, Case::Lower, false),
        ] {
            assert_eq!(check(en, en_f, current, case, layout_only), None);
        }
        let keys: Vec<_> = "akuf."
            .chars()
            .map(|c| {
                (
                    c,
                    crate::keymap::convert_selection(&c.to_string())
                        .chars()
                        .next()
                        .unwrap(),
                )
            })
            .collect();
        for outcome in [
            crate::layout::LayoutSwitch::Switched,
            crate::layout::LayoutSwitch::Failed,
        ] {
            let result = check_and_correct(
                &keys,
                |key| Some(key.0),
                |key| Some(key.1),
                |_| false,
                Run::default(),
                dict(&[]),
                dict(&["שלום"]),
                Some(Language::English),
                false,
                |_| outcome,
            );
            if outcome.changed() {
                assert_eq!(
                    result.fix,
                    Some(Fix::LayoutSpelling {
                        text: "שלום.".into(),
                        lang: Language::Hebrew
                    })
                );
                assert_eq!(result.rule, Some("layout+spelling"));
            } else {
                assert_eq!(result.fix, None);
                assert_eq!(result.rule, None);
            }
        }
    }

    #[test]
    fn phrase_disambiguation_composes_with_layout_and_respects_planner_guards() {
        let en = dict(&["cafe", "cake"]);
        let en_f = freq(&[("cafe", 100), ("cake", 100)]);
        let mut context = crate::complete::PhraseContext::default();
        context.observe("birthday", false);
        let check = |current, case, he, layout_only, context| {
            plan_option(
                Reading::of("caxe"),
                Reading::of("בשסק"),
                &[],
                &[],
                current,
                Run::default(),
                case,
                en,
                he,
                en_f,
                nofreq(),
                layout_only,
                context,
                &mut String::new(),
                &mut true,
            )
        };
        let empty_he = dict(&[]);
        assert_eq!(
            check(Some(Language::English), Case::Lower, empty_he, false, None),
            None
        );
        assert_eq!(
            check(
                Some(Language::English),
                Case::Lower,
                empty_he,
                false,
                Some(&context)
            ),
            Some(Plan::Spell {
                text: "cake".into()
            })
        );
        assert_eq!(
            check(
                Some(Language::Hebrew),
                Case::Lower,
                empty_he,
                false,
                Some(&context)
            ),
            Some(Plan::SwitchAndSpell {
                lang: Language::English,
                text: "cake".into()
            })
        );
        for (current, case, he, layout_only) in [
            (None, Case::Lower, empty_he, false),
            (Some(Language::English), Case::Upper, empty_he, false),
            (Some(Language::English), Case::Lower, empty_he, true),
            (Some(Language::Hebrew), Case::Lower, dict(&["בשסק"]), false),
        ] {
            assert_eq!(check(current, case, he, layout_only, Some(&context)), None);
        }
    }

    #[test]
    fn spelling_fixes_a_typo_the_layout_pipeline_passed_on() {
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        let en_f = freq(&[("hello", 500)]);
        // "helo" is not a word in English and its Hebrew reading is gibberish,
        // so the layout pipeline declines — and the speller takes over.
        assert_eq!(
            plan_for("helo", "יקךם", Some(Language::English), en, he, en_f),
            Some(Plan::Spell {
                text: "hello".to_string()
            })
        );
    }

    #[test]
    fn layout_switch_wins_over_spelling() {
        // The keys are one edit from "hello" AND spell a real Hebrew word. The
        // layout reading is exact rather than a guess, so it wins — and because
        // a single plan comes back, the speller never also runs.
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        let en_f = freq(&[("hello", 500)]);
        assert_eq!(
            plan_for("helo", "שלום", Some(Language::English), en, he, en_f),
            Some(Plan::Switch {
                lang: Language::Hebrew,
                start: 0
            })
        );
    }

    #[test]
    fn spell_corrected_word_is_not_also_layout_switched() {
        // The user's case: a slight misspelling gets corrected, and the fact
        // that the *corrected* word's keys also read as a real Hebrew word must
        // not flip it. The plan is a Spell, which performs no layout switch,
        // and the injected keys are never fed back through the checker.
        let en = dict(&["hello"]);
        // "ימךךם" is what the keys of "hello" read as in Hebrew — a dictionary
        // word here, so a re-check would have switched.
        let he = dict(&["ימךךם", "שלום"]);
        let en_f = freq(&[("hello", 500)]);
        let plan = plan_for("helo", "יקךם", Some(Language::English), en, he, en_f);
        assert_eq!(
            plan,
            Some(Plan::Spell {
                text: "hello".to_string()
            })
        );
        assert!(!matches!(plan, Some(Plan::Switch { .. })));
    }

    #[test]
    fn spelling_yields_to_a_hebrew_reading() {
        // The Hebrew reading is a prefixed real word: not confident enough for
        // the layout pipeline to switch, but definitely not ours to rewrite.
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        let en_f = freq(&[("hello", 500)]);
        assert_eq!(
            plan_for("helo", "ושלום", Some(Language::English), en, he, en_f),
            None
        );
    }

    #[test]
    fn wrong_layout_misspellings_stack_for_every_letter_shape() {
        // Generate a family of unrelated candidates. Every typo drops half of
        // a doubled letter, which is one generic channel rule. The planner must
        // compose every accepted result with a layout switch; no named word is
        // granted special behavior.
        for letter in b'a'..=b'z' {
            let letter = char::from(letter);
            let corrected = format!("ba{letter}{letter}er");
            let typed = format!("ba{letter}er");
            let en = dict(&[&corrected]);
            let he = dict(&[]);
            let en_f = freq(&[(&corrected, 100)]);
            assert_eq!(
                plan_for(&typed, "טקסט", Some(Language::Hebrew), en, he, en_f),
                Some(Plan::SwitchAndSpell {
                    lang: Language::English,
                    text: corrected.clone(),
                }),
                "{typed} should pass through both pipelines"
            );
        }
    }

    #[test]
    fn rare_dictionary_typos_stack_without_word_specific_rules() {
        for letter in b'a'..=b'z' {
            let letter = char::from(letter);
            let corrected = format!("ba{letter}{letter}er");
            let typed = format!("ba{letter}er");
            let en = dict(&[&typed, &corrected]);
            let he = dict(&[]);
            let en_f = freq(&[(&corrected, 100)]);
            for current in [Language::English, Language::Hebrew] {
                assert_eq!(
                    plan_for(&typed, "טקסט", Some(current), en, he, en_f),
                    Some(compose_spelling(
                        current,
                        Language::English,
                        corrected.clone()
                    )),
                    "{typed} in {current:?}"
                );
            }
        }
    }

    #[test]
    fn spelling_composition_depends_only_on_layout() {
        for len in 1..=64 {
            let candidate: String = (0..len)
                .map(|index| char::from(b'a' + (index % 26) as u8))
                .collect();
            assert_eq!(
                compose_spelling(Language::English, Language::English, candidate.clone()),
                Plan::Spell {
                    text: candidate.clone(),
                }
            );
            assert_eq!(
                compose_spelling(Language::Hebrew, Language::English, candidate.clone()),
                Plan::SwitchAndSpell {
                    lang: Language::English,
                    text: candidate,
                }
            );
        }
    }

    #[test]
    fn stacked_spelling_never_overrides_any_real_current_layout_word() {
        for (index, letter) in (b'a'..=b'z').enumerate() {
            let letter = char::from(letter);
            let corrected = format!("ba{letter}{letter}er");
            let typed = format!("ba{letter}er");
            let current_word = format!(
                "מ{}ה",
                char::from_u32(0x05d0 + index as u32).expect("Hebrew letter")
            );
            let en = dict(&[&corrected]);
            let he = dict(&[&current_word]);
            let en_f = freq(&[(&corrected, 100)]);

            assert_eq!(
                plan_for(&typed, &current_word, Some(Language::Hebrew), en, he, en_f,),
                None,
                "current-layout dictionary membership must win for {current_word}"
            );
        }
    }

    #[test]
    fn known_word_is_never_spell_corrected() {
        // A real English word is left alone even when a far more common word is
        // one edit away.
        let en = dict(&["form", "from"]);
        let he = dict(&[]);
        let en_f = freq(&[("from", 10), ("form", 900)]);
        assert_eq!(
            plan_for("form", "בםרצ", Some(Language::English), en, he, en_f),
            None
        );
    }

    #[test]
    fn short_dictionary_words_and_names_survive_automatic_rewrites() {
        for (language, words) in [
            (
                Language::English,
                &[
                    "fele", "juts", "kome", "welk", "Elad", "Miron", "Maayan", "Harel", "Noach",
                    "Eliav", "Ayal", "Danna", "Shani", "Shira", "Shiri",
                ][..],
            ),
            (Language::Hebrew, &["נואף", "נואף."][..]),
        ] {
            for &word in words {
                let (result, _, details) = crate::explain::preview(word, language, None).unwrap();
                assert_eq!(result, word, "{details}");
            }
        }
        assert_eq!(
            crate::explain::preview("Kewboard", Language::English, None)
                .unwrap()
                .0,
            "Keyboard"
        );
        assert!(possible_hebrew_name("shani", he_dict()));
        assert!(!possible_hebrew_name("shani", Dict::new("שן\n")));
        assert!(possible_hebrew_name("elad", he_dict()));
        assert!(!possible_hebrew_name("elad", Dict::new("אלד\n")));
    }

    #[test]
    fn vowel_initial_and_adjacent_vowel_names_require_the_whole_hebrew_form() {
        for word in ["aviva", "ilana", "liora", "ariela", "moria", "aharon"] {
            assert!(possible_hebrew_name(word, he_dict()), "{word}");
            assert!(!possible_hebrew_name(word, Dict::new("א\nליאור\n")));
        }
        for word in ["alwys", "exampel", "recieve", "welcom", "arenab"] {
            assert!(!possible_hebrew_name(word, he_dict()), "{word}");
        }
    }

    #[test]
    fn case_is_read_off_the_shift_states() {
        assert_eq!(Case::of(&[false, false, false]), Case::Lower);
        assert_eq!(Case::of(&[true, false, false]), Case::Title);
        assert_eq!(Case::of(&[true, true, true]), Case::Upper);
        assert_eq!(Case::of(&[true]), Case::Title, "one letter is a capital");
        assert_eq!(Case::of(&[true, false, true]), Case::Mixed);
        assert_eq!(Case::of(&[false, true, false]), Case::Mixed);
        assert_eq!(Case::of(&[]), Case::Lower);
    }

    #[test]
    fn case_is_reapplied_to_the_replacement() {
        assert_eq!(Case::Lower.apply("hello"), "hello");
        assert_eq!(Case::Title.apply("hello"), "Hello");
        assert_eq!(Case::Upper.apply("hello"), "HELLO");
        // An expansion keeps its own inner capitals under Title case.
        assert_eq!(Case::Title.apply("by the way"), "By the way");
        assert_eq!(Case::Title.apply("\"by the way\""), "\"By the way\"");
        assert_eq!(Case::Title.apply("école"), "école");
        assert_eq!(Case::Upper.apply("weiß"), "WEIß");
        // Hebrew has no case, so the pattern is a no-op there.
        assert_eq!(Case::Title.apply("שלום"), "שלום");
    }

    #[test]
    fn an_all_caps_token_is_never_spell_corrected() {
        // Acronyms are not misspellings: "NASA" is not a mistyped "nada".
        let en = dict(&["nada"]);
        let he = dict(&[]);
        let en_f = freq(&[("nada", 500)]);
        assert_eq!(
            plan_cased(
                "nasa",
                "מקק",
                Some(Language::English),
                Case::Upper,
                en,
                he,
                en_f
            ),
            None
        );
        // The same letters typed normally are still fair game.
        assert_eq!(
            plan_cased(
                "nasa",
                "מקק",
                Some(Language::English),
                Case::Lower,
                en,
                he,
                en_f
            ),
            Some(Plan::Spell {
                text: "nada".to_string()
            })
        );
    }

    #[test]
    fn an_all_caps_word_is_still_layout_switched() {
        // Case only silences the *speller*: keys that literally spell a Hebrew
        // word were still typed in the wrong layout, shouting or not.
        let en = dict(&[]);
        let he = dict(&["שלום"]);
        assert_eq!(
            plan_cased(
                "akuo",
                "שלום",
                Some(Language::English),
                Case::Upper,
                en,
                he,
                nofreq()
            ),
            Some(Plan::Switch {
                lang: Language::Hebrew,
                start: 0
            })
        );
    }

    /// Build the reading the fold would produce for `text`, where `shifted`
    /// lists the characters that were typed with shift held.
    fn read<'a>(text: &'a str, trusted_shift: bool, shifted: &[char]) -> Reading<'a> {
        let mut word_end = 0;
        for (i, c) in text.char_indices() {
            if in_word(c, shifted.contains(&c), trusted_shift) {
                word_end = i + c.len_utf8();
            }
        }
        Reading::new(text, word_end)
    }

    #[test]
    fn a_word_ends_before_the_punctuation_that_follows_it() {
        // The end of a clause or a sentence is where words most often end, so
        // this is the difference between correcting most of what is typed and
        // correcting only what is followed by a space.
        let r = read("hello,", true, &[]);
        assert_eq!(r.word, "hello");
        assert_eq!(r.tail, ",");
        assert_eq!(r.full, "hello,");
        // Several at once — a quoted word ending a sentence.
        assert_eq!(read("hello.\"", true, &['"']).word, "hello");
        // Punctuation inside a word is part of it.
        assert_eq!(read("don't", true, &[]).word, "don't");
        // A digit is not punctuation: `utf8` is one token, not `utf` plus junk.
        assert_eq!(read("utf8", true, &[]).word, "utf8");
        // Nothing to set aside.
        assert_eq!(read("hello", true, &[]).tail, "");
        // The whole buffer is punctuation: no word at all, and no panic.
        assert_eq!(read("...", true, &[]).word, "");
        // Under a map with no shifted forms (Hebrew), a character typed with
        // shift is kept: we don't know it is really the character on screen.
        assert_eq!(read("שלום1", false, &['1']).word, "שלום1");
        assert_eq!(read("שלום.", false, &['.']).word, "שלום.");
        assert_eq!(read("שלום'", false, &['\'']).word, "שלום'");
        assert_eq!(read("שלוםש", false, &['ש']).word, "שלוםש");
        // Already mapped shifted symbols have a known visible reading.
        assert_eq!(read("שלום!", false, &['!']).word, "שלום");
        assert_eq!(read("שלום?", false, &['?']).tail, "?");
        assert_eq!(read("שלום.", false, &[]).word, "שלום");
    }

    #[test]
    fn shifted_punctuation_preserves_automatic_layout_and_spelling_fixes() {
        let physical_keys = |text: &str| {
            text.chars()
                .map(|c| {
                    #[cfg(target_os = "linux")]
                    let (en, he, shift) = {
                        let (key, shift) = crate::keymap::english_char_to_evkey_shifted(c).unwrap();
                        (
                            crate::keymap::evkey_to_english_char_shifted(key, shift),
                            crate::keymap::evkey_to_hebrew_char(key),
                            shift,
                        )
                    };
                    #[cfg(not(target_os = "linux"))]
                    let (en, he, shift) = {
                        let (key, shift) = crate::keymap::english_char_to_key(c).unwrap();
                        (
                            crate::keymap::key_to_english_char_shifted(key, shift),
                            crate::keymap::key_to_hebrew_char(key),
                            shift,
                        )
                    };
                    (en.unwrap(), he.unwrap(), shift)
                })
                .collect::<Vec<_>>()
        };
        let shifted_hebrew = |key: (char, char, bool)| {
            crate::keymap::hebrew_char_shifted(Some(key.0), Some(key.1), key.2)
        };
        for (physical, current, expected) in [
            (",usv", Language::English, "תודה"),
            ("t,v", Language::English, "אתה"),
            ("t,", Language::English, "את"),
            ("zt,", Language::English, "זאת"),
            ("kgauu,!", Language::English, "לעשות!"),
            ("gcrrh,", Language::English, "עברית"),
            ("akuo,", Language::English, "שלום,"),
            ("akuo!", Language::English, "שלום!"),
            ("akuo?", Language::English, "שלום?"),
            ("akuo:", Language::English, "שלום:"),
            (",ussv!", Language::Hebrew, "תודה!"),
            (",ussv?", Language::Hebrew, "תודה?"),
            (",ussv:", Language::Hebrew, "תודה:"),
            ("recieve!", Language::Hebrew, "receive!"),
            ("recieve?", Language::Hebrew, "receive?"),
            ("recieve/", Language::Hebrew, "receive."),
            ("recieve'", Language::Hebrew, "receive,"),
            ("recieve`", Language::Hebrew, "receive;"),
            ("receive/", Language::Hebrew, "receive."),
            ("vtr.!", Language::English, "הארץ!"),
            ("akuo/", Language::English, "שלום."),
            ("(akuo!)", Language::English, "(שלום!)"),
            ("\"akuo?\"", Language::English, "\"שלום?\""),
            ("),ussv!(", Language::Hebrew, "(תודה!)"),
            ("\"recieve!\"", Language::Hebrew, "\"receive!\""),
            (")recieve/(", Language::Hebrew, "(receive.)"),
        ] {
            let keys = physical_keys(physical);
            let visible: String = keys
                .iter()
                .map(|&key| match current {
                    Language::English => key.0,
                    Language::Hebrew => shifted_hebrew(key).unwrap(),
                })
                .collect();
            let result = check_and_correct(
                &keys,
                |key| Some(key.0),
                shifted_hebrew,
                |key| key.2,
                Run::default(),
                en_dict(),
                he_dict(),
                Some(current),
                false,
                |_| crate::layout::LayoutSwitch::Switched,
            );
            let after = match result.fix {
                Some(Fix::Layout { start, text, .. }) => {
                    visible.chars().take(start).collect::<String>() + &text
                }
                Some(Fix::Spelling { text, .. } | Fix::LayoutSpelling { text, .. }) => text,
                other => panic!("{visible:?}: {other:?}; {}", result.details),
            };
            assert_eq!(after, expected, "{visible:?}");
        }

        for physical in ["a,", "I,", "T,", "hello,", "ngfru,,"] {
            let keys = physical_keys(physical);
            let result = check_and_correct(
                &keys,
                |key| Some(key.0),
                shifted_hebrew,
                |key| key.2,
                Run::default(),
                en_dict(),
                he_dict(),
                Some(Language::English),
                false,
                |_| crate::layout::LayoutSwitch::Switched,
            );
            assert!(result.fix.is_none(), "{physical:?}: {}", result.details);
        }

        // Generic callers may still supply unshifted Hebrew mappings. Their
        // unresolved shifted characters must not become replacement text.
        for (physical, current) in [("akuo!", Language::English), (",ussv!", Language::Hebrew)] {
            let keys = physical_keys(physical);
            assert!(check_and_correct(
                &keys,
                |key| Some(key.0),
                |key| Some(key.1),
                |key| key.2,
                Run::default(),
                en_dict(),
                he_dict(),
                Some(current),
                false,
                |_| crate::layout::LayoutSwitch::Switched,
            )
            .fix
            .is_none());
        }
    }

    #[test]
    fn a_word_typed_in_the_wrong_layout_is_still_fixed_at_a_full_stop() {
        // The keys spell "שלום" plus the Hebrew layout's period. Before the
        // word/punctuation split this asked the dictionary about "שלום." and
        // got nothing, so ending a sentence meant losing the correction.
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        let plan = plan_option(
            read("akuo/", true, &[]),
            read("שלום.", false, &[]),
            &[],
            &[],
            Some(Language::English),
            Run::default(),
            Case::Lower,
            en,
            he,
            nofreq(),
            nofreq(),
            false,
            None,
            &mut String::new(),
            &mut true,
        );
        assert_eq!(
            plan,
            Some(Plan::Switch {
                lang: Language::Hebrew,
                start: 0
            })
        );
    }

    #[test]
    fn a_spelling_fix_keeps_the_punctuation_it_was_typed_with() {
        // The caller erases the comma along with the word, so a replacement
        // without it deletes it from the user's text.
        assert_eq!(respelled("receive", Case::Lower, ","), "receive,");
        assert_eq!(respelled("receive", Case::Title, "."), "Receive.");
        assert_eq!(respelled("receive", Case::Lower, ""), "receive");
        // The case pattern belongs to the word, not to what follows it.
        assert_eq!(respelled("by the way", Case::Title, "!"), "By the way!");
    }

    #[test]
    fn the_speller_sees_the_word_without_its_punctuation() {
        let en = dict(&["hello"]);
        let he = dict(&[]);
        let en_f = freq(&[("hello", 500)]);
        assert_eq!(
            plan_option(
                read("helo,", true, &[]),
                read("יקךם,", false, &[]),
                &[],
                &[],
                Some(Language::English),
                Run::default(),
                Case::Lower,
                en,
                he,
                en_f,
                nofreq(),
                false,
                None,
                &mut String::new(),
                &mut true,
            ),
            Some(Plan::Spell {
                text: "hello".to_string()
            })
        );
    }

    #[test]
    fn the_run_is_the_streak_at_the_end_not_the_majority() {
        let mut h = History::default();
        assert_eq!(h.run(), Run { lang: None, len: 0 });
        h.push(Language::Hebrew);
        h.push(Language::Hebrew);
        h.push(Language::Hebrew);
        assert_eq!(
            h.run(),
            Run {
                lang: Some(Language::Hebrew),
                len: 3
            }
        );
        // One English word breaks the run rather than being outvoted by the
        // three Hebrew ones behind it.
        h.push(Language::English);
        assert_eq!(
            h.run(),
            Run {
                lang: Some(Language::English),
                len: 1
            }
        );
    }

    #[test]
    fn the_run_forgets_the_distant_past_and_a_moved_cursor() {
        let mut h = History::default();
        for _ in 0..RUN_MEMORY * 3 {
            h.push(Language::Hebrew);
        }
        // Bounded: a daemon running for weeks must not accumulate one entry per
        // word for the whole of it.
        assert_eq!(h.recent.len(), RUN_MEMORY);
        assert_eq!(h.run().len as usize, RUN_MEMORY);
        h.clear();
        assert_eq!(h.run(), Run { lang: None, len: 0 });
    }

    #[test]
    fn only_an_unambiguous_reading_counts_as_evidence() {
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        assert_eq!(observed("hello", "ימךךם", en, he), Some(Language::English));
        assert_eq!(observed("akuo", "שלום", en, he), Some(Language::Hebrew));
        // A word in both layouts says nothing about which one is being written…
        let both_en = dict(&["go"]);
        let both_he = dict(&["עט"]);
        assert_eq!(observed("go", "עט", both_en, both_he), None);
        // …and neither does a word in neither: a name or a typo is not evidence
        // about the language, and guessing one would make the run noise.
        assert_eq!(observed("qqqq", "ננננ", en, he), None);
    }

    #[test]
    fn a_run_in_the_other_language_resolves_a_homograph() {
        // Both readings are real words, and the frequency gap is nowhere near
        // the FREQ_RARER_FACTOR the tie-break demands on its own — "go" is only
        // three times commoner than "עט", and well outside the top 2000.
        let en = dict(&["go"]);
        let he = dict(&["עט"]);
        let en_f = freq(&[("go", 6_000)]);
        let he_f = freq(&[("עט", 18_000)]);
        // Typing in Hebrew with no history: the user's own layout wins, which
        // is the behaviour every other test here pins.
        assert_eq!(
            decide_known(
                "go",
                "עט",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                en_f,
                he_f
            ),
            None
        );
        // The same word after two English words is not ambiguous any more.
        let run = Run {
            lang: Some(Language::English),
            len: 2,
        };
        assert_eq!(
            decide_known("go", "עט", Language::Hebrew, run, en, he, en_f, he_f),
            Some(Language::English)
        );
        // A run in the layout the user is already in argues for nothing — it
        // agrees with the guard, which was going to keep the word anyway.
        let same = Run {
            lang: Some(Language::Hebrew),
            len: 5,
        };
        assert_eq!(
            decide_known("go", "עט", Language::Hebrew, same, en, he, en_f, he_f),
            None
        );
    }

    #[test]
    fn one_word_is_not_a_run() {
        // The run is built out of the pipelines' own conclusions, so a single
        // word must not be enough to justify the next one — otherwise one wrong
        // call licenses the one after it.
        let en = dict(&["go"]);
        let he = dict(&["עט"]);
        let en_f = freq(&[("go", 6_000)]);
        let he_f = freq(&[("עט", 18_000)]);
        let one = Run {
            lang: Some(Language::English),
            len: 1,
        };
        assert_eq!(
            decide_known("go", "עט", Language::Hebrew, one, en, he, en_f, he_f),
            None
        );
    }

    #[test]
    fn a_run_never_overrides_a_word_the_other_layout_does_not_know() {
        // The run loosens the *tie-break* between two real words. It is not a
        // licence to switch on a reading that is not a word at all, which is
        // what would turn a name typed mid-sentence into gibberish.
        let en = dict(&["hello"]);
        let he = dict(&["שלום"]);
        let run = Run {
            lang: Some(Language::Hebrew),
            len: 5,
        };
        assert_eq!(
            decide_known(
                "qqqq",
                "ננננ",
                Language::English,
                run,
                en,
                he,
                nofreq(),
                nofreq()
            ),
            None
        );
    }

    #[test]
    fn hebrew_prefixes_stack_but_only_the_way_hebrew_stacks_them() {
        let he = dict(&["בית", "שלום"]);
        // The word itself, and one prefix, as before.
        assert!(matches_hebrew("בית", he));
        assert!(matches_hebrew("הבית", he));
        assert!(matches_hebrew("ובית", he));
        // Two, for the pairs that are actually written.
        assert!(matches_hebrew("והבית", he), "and-the-house");
        assert!(matches_hebrew("ולבית", he), "and-to-house");
        assert!(matches_hebrew("כשבית", he), "when-house");
        assert!(matches_hebrew("שהשלום", he), "that-the-peace");
        // Not the pairs that are not: ל+ה contracts to plain ל in writing, so
        // "להבית" is not a form anyone types and matching it would only widen
        // the guard for nothing.
        assert!(!matches_hebrew("להבית", he));
        assert!(!matches_hebrew("בהבית", he));
        // A stem too short to be a stem, and a stem that is not a word.
        assert!(!matches_hebrew("ושב", he));
        assert!(!matches_hebrew("והספר", he));
        assert!(matches_hebrew("וכשבית", he));
        assert!(matches_hebrew("ושלשלום", he));
        assert!(matches_hebrew("כשהבית", he));
        assert!(!matches_hebrew("ולהבית", he));
        assert!(matches_hebrew("וכשהבית", he));
        assert!(!matches_hebrew("ולההבית", he));
    }

    #[test]
    fn the_short_word_gate_asks_how_common_a_word_is_not_only_how_long() {
        let common = freq(&[("של", 40), ("go", 120)]);
        // Common short words remain eligible with the shipped default.
        assert!(!too_short_to_trigger(
            "של",
            Language::Hebrew,
            true,
            nofreq(),
            common
        ));
        // Switched off, a short reading nobody types is the collision it is for…
        assert!(too_short_to_trigger(
            "סלב",
            Language::Hebrew,
            false,
            nofreq(),
            common
        ));
        assert!(too_short_to_trigger(
            "xkc",
            Language::English,
            false,
            nofreq(),
            common
        ));
        // …and a short reading everybody types is the opposite of one. This is
        // what the bare length cutoff could not tell apart: "של" and "סלב" are
        // both three characters.
        assert!(!too_short_to_trigger(
            "של",
            Language::Hebrew,
            false,
            nofreq(),
            common
        ));
        assert!(!too_short_to_trigger(
            "go",
            Language::English,
            false,
            common,
            nofreq()
        ));
        // A short word that is merely *in* the list is not enough — it has to be
        // near the top of it.
        let rare = freq(&[("עט", 9_000)]);
        assert!(!too_short_to_trigger(
            "עט",
            Language::Hebrew,
            true,
            nofreq(),
            rare
        ));
        let boundary = freq(&[("עט", SHORT_ENABLED_MAX), ("מהצ", SHORT_ENABLED_MAX + 1)]);
        assert!(!too_short_to_trigger(
            "עט",
            Language::Hebrew,
            true,
            nofreq(),
            boundary
        ));
        assert!(too_short_to_trigger(
            "מהצ",
            Language::Hebrew,
            true,
            nofreq(),
            boundary
        ));
        assert!(too_short_to_trigger(
            "מהצ",
            Language::Hebrew,
            true,
            nofreq(),
            nofreq()
        ));
        assert!(too_short_to_trigger(
            "עט",
            Language::Hebrew,
            false,
            nofreq(),
            rare
        ));
        // Long readings are none of the gate's business either way.
        assert!(!too_short_to_trigger(
            "שלום",
            Language::Hebrew,
            false,
            nofreq(),
            nofreq()
        ));
    }

    #[test]
    fn less_common_short_layout_targets_need_ranked_unambiguous_evidence() {
        let en = dict(&["mat"]);
        let he = dict(&["סלב"]);
        let english = freq(&[("mat", 40_000)]);
        let hebrew = freq(&[("סלב", 40_000)]);
        let he_run = Run {
            lang: Some(Language::Hebrew),
            len: 2,
        };
        let en_run = Run {
            lang: Some(Language::English),
            len: 2,
        };
        assert_eq!(
            decide_known(
                "xkc",
                "סלב",
                Language::English,
                he_run,
                en,
                he,
                english,
                hebrew
            ),
            Some(Language::Hebrew)
        );
        assert_eq!(
            decide_known(
                "mat",
                "צשא",
                Language::Hebrew,
                en_run,
                en,
                he,
                english,
                hebrew
            ),
            Some(Language::English)
        );
        assert_eq!(
            decide_unknown("xkc", "סלב", he_run, en, he, english, hebrew),
            Some(Language::Hebrew)
        );
        assert_eq!(
            decide_known(
                "xkc",
                "סלב",
                Language::English,
                he_run,
                en,
                he,
                english,
                nofreq()
            ),
            None
        );
        assert_eq!(
            decide_known(
                "xkc",
                "סלב",
                Language::English,
                he_run,
                en,
                he,
                english,
                freq(&[("סלב", 50_001)])
            ),
            None
        );
        assert!(too_short_in_run(
            "סלב",
            Language::Hebrew,
            false,
            he_run,
            english,
            hebrew
        ));
        assert_eq!(
            decide_known(
                "mat",
                "סלב",
                Language::English,
                he_run,
                en,
                he,
                english,
                hebrew
            ),
            None,
            "a wider short-word cutoff does not relax homograph protection"
        );
        for run in [
            Run::default(),
            Run {
                lang: Some(Language::Hebrew),
                len: 1,
            },
            en_run,
        ] {
            assert_eq!(
                decide_known(
                    "xkc",
                    "סלב",
                    Language::English,
                    run,
                    en,
                    he,
                    english,
                    hebrew
                ),
                None
            );
        }
    }

    #[test]
    fn homograph_no_switch_when_other_reading_uncommon() {
        // The other reading is a real word but not common enough (rank beyond
        // FREQ_COMMON_MAX) → don't override the current layout.
        let en = dict(&["go"]);
        let he = dict(&["עט"]);
        let en_f = freq(&[("go", 9000)]); // real word, but rare
        let he_f = nofreq();
        assert_eq!(
            decide_known(
                "go",
                "עט",
                Language::Hebrew,
                Run::default(),
                en,
                he,
                en_f,
                he_f
            ),
            None
        );
    }
}
