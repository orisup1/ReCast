//! In-language English spelling autocorrect — the second correction pipeline.
//!
//! The layout pipeline in `dictionary.rs` compares the *same keystrokes* read
//! under two layouts. This one stays inside a single language: the keystrokes
//! read as English, but the result is not an English word, so we look for the
//! word the user meant — a near-miss of a common English word.
//!
//! # The model
//!
//! This is a noisy-channel corrector in the shape Kernighan, Church and Gale
//! gave it: the user knew the word `c` they wanted and the channel (their
//! hands, their memory of the spelling) turned it into what we saw, `t`. The
//! correction is
//!
//! ```text
//!     argmax_c  P(c) · P(t | c)
//! ```
//!
//! — a *prior*, how likely anyone was to want that word at all, times a
//! *channel model*, how likely that word was to come out looking like this.
//! Both matter, and the classic failure of edit-distance correctors is to keep
//! only the second: ranking by distance and using frequency merely to break
//! ties makes the channel infinitely more important than the prior, so a
//! marginally cheaper edit into a word nobody types beats an obvious edit into
//! a word everybody does. Here the two are added in log space
//! ([`score`]), so a candidate can win either by being the likelier slip or by
//! being the far likelier word.
//!
//! The channel model is Brill and Moore's: not single characters, but *generic
//! string-to-string edits*, `α → β`, so `ph` → `f` or `ant` → `ent` is one
//! event rather than two or three unrelated ones. That is what lets it reach
//! the misspellings people actually produce — `dependant`, `recieve`, `fone` —
//! which single-character models can only reach by paying full price per
//! letter. Brill and Moore learn the rules and their probabilities from a
//! corpus of misspelling/correction pairs; we have no such corpus, so [`RULES`]
//! is hand-written from the standard English confusions and priced by hand.
//! Their other finding is kept too: edits are conditioned on *where in the word*
//! they happen, because a slip in the opening letters is far rarer than one in
//! the middle (see [`position_penalty`]).
//!
//! # Precision
//!
//! Precision matters far more than recall: a wrong layout switch is at least
//! reversible in the user's head ("I was in the wrong layout"), while a wrong
//! spelling fix silently rewrites a name or an identifier into a different
//! word. So the posterior only ranks candidates that have already cleared a set
//! of hard gates:
//!
//! * dictionary words seen in the frequency corpus are protected; unobserved
//!   entries require a cheap edit into a very common word,
//! * it is not a token the corpus sees often enough to be deliberate — a name
//!   or a handle rather than a typo (see [`correct_with`]),
//! * it is long enough to be a real typo rather than an initialism (`min_len`),
//! * the channel cost is within the budget for a word that length (see
//!   [`budget_for`]) — one edit on a short word, up to three on a long one,
//! * the candidate is a *common* word — inside a rank budget that shrinks as
//!   the edit gets more speculative ([`rank_budget`]) — as well as a dictionary
//!   word.
//!
//! # How candidates are found
//!
//! Rather than generating the ring of all strings one edit away (which explodes
//! past distance 1 — 26² insertions of insertions), we scan the frequency list
//! itself and score each entry. The sorted list gives narrow runs for unchanged
//! openings, transpositions (`hte` → `the`) and spelling rules (`fone` →
//! **ph**`one`). Other changed openings use the same channel to bound two- and
//! three-letter prefixes before scanning their runs, so a second nearby typo
//! does not have to leave an intact opening anchor. Length, letter count, subsequence, rank
//! and posterior bounds reject candidates before expensive alignments.
//!
//! Everything here is pure and dictionary-driven, so it is unit testable and
//! never touches the OS.

pub(crate) mod hebrew;
mod lexicon;
mod morphology;
pub(crate) use lexicon::{apostrophe_form_rank, reviewed_repair};
mod rules;

use std::collections::HashSet;

use rules::{rules_by_last_byte, LOOKBACK, RULES};
#[cfg(test)]
use rules::{COST_HOMOPHONE, COST_SPELLING, MAX_RULE_LEN};

use crate::config::Config;
use crate::dictionary::{Dict, Freq};
use crate::types::Abstain;

/// Longest word we try to correct. Beyond this a "word" is almost certainly a
/// URL fragment, a path or an identifier, and scanning for a correction gets
/// pointlessly wide.
const MAX_LEN: usize = 24;

// ─────────────────────────────────────────────────────────────────────────────
// Channel costs, in negative-log-probability units where one ordinary edit — a
// wrong, missing or extra letter with nothing to explain it — is `COST_EDIT`.
// Everything else is priced relative to that by how often people actually do
// it, which is what lets the search rank two candidates the same *number* of
// edits away.
// ─────────────────────────────────────────────────────────────────────────────

/// One plain edit: the unit the distance budget is denominated in.
const COST_EDIT: u32 = 100;
/// Substituting a key for the one **beside it in the same row** — the classic
/// fat finger, and by far the most common wrong-letter typo. The hand is
/// already on that row and the finger lands one key over.
///
/// This is the cheapest ordinary substitution.
const COST_ADJACENT_ROW: u32 = 65;
/// The same slip onto the row above or below (`g` for `t`, `g` for `b`). Still
/// a finger in the wrong place, but reaching across rows is a deliberate
/// movement that goes wrong less often than sliding along one.
const COST_ADJACENT_DIAG: u32 = 72;
/// An **extra** letter next to one of its neighbours on the keyboard: the hand
/// caught a second key on its way past (`worjk` for `work`, `mnake` for
/// `make`). Distinct from a stray letter the writer believed in — that is a
/// misspelling and still costs a full edit — and dearer than a fat-fingered
/// substitution, since hitting two keys is less common than hitting the wrong
/// one.
const COST_STRAY_KEY: u32 = 70;
/// Two letters typed in the wrong order.
const COST_TRANSPOSE: u32 = 60;
/// Moving a letter across two neighbours is two overlapping transpositions.
const COST_ROTATE: u32 = 2 * COST_TRANSPOSE;
/// Half of a double letter dropped (`hello` → `helo`) or a single letter typed
/// twice (`help` → `hellp`). The most frequent real-world typo there is.
const COST_DOUBLE: u32 = 55;
/// One vowel for another (`seperate` → `separate`). Not a finger slip but a
/// spelling doubt, and still far likelier than an arbitrary letter swap.
const COST_VOWEL: u32 = 85;

/// Surcharge on an edit that lands on the word's **first** letter. Brill and
/// Moore condition every edit on its position in the word for exactly this
/// reason: people get the opening of a word right far more reliably than the
/// middle, and rewriting it is the most damaging kind of wrong correction —
/// it is what turns a name into an unrelated word. Priced so that a first-letter
/// substitution alone (100 + 90) needs a two-edit budget to be affordable.
const COST_INITIAL: u32 = 90;
/// The same idea, much weaker, for the second letter.
const COST_SECOND: u32 = 25;

/// Shortest word allowed a two-edit correction. Below this, two edits change so
/// much of the word that the "correction" is usually a different word — and
/// short unknown tokens are overwhelmingly names, which is exactly what must
/// not be rewritten.
const DIST2_MIN_LEN: usize = 6;
/// Shortest word allowed a three-edit correction. A word this long that is
/// three edits from a very common word is almost always that word, badly typed.
const DIST3_MIN_LEN: usize = 8;

/// A two-edit suggestion has to be this many times more common than a one-edit
/// one would need to be: two edits is a much weaker signal, so only genuinely
/// frequent words are allowed to win that way.
const DIST2_RANK_FACTOR: u32 = 2;
/// Same for three edits, harder still.
const DIST3_RANK_FACTOR: u32 = 5;

// ─────────────────────────────────────────────────────────────────────────────
// The prior, P(c).
// ─────────────────────────────────────────────────────────────────────────────

/// Weight of the prior against the channel. Word frequencies are Zipfian, so
/// the negative log probability of a word is essentially the log of its rank,
/// and this is the exchange rate between "log ranks" and "channel cost units".
///
/// At 8, a word ten times more common than another is worth ~18 cost units —
/// less than the gap between a finger slip and a plain edit. That is the
/// intended balance, and the calibration tests against the real corpus are what
/// set it: any higher and `fomr` starts resolving to the far more common `for`
/// rather than the obvious transposition of `form`.
const PRIOR_WEIGHT: f32 = 8.0;

/// Added to a rank before taking its log, so rank 0 is finite and the very top
/// of the list isn't spread out absurdly far from the rest of it.
const PRIOR_SMOOTHING: f32 = 10.0;
const MAX_PERSONAL_DISCOUNT: f32 = 50.0;
/// Abstain when two distinct words have almost the same posterior score.
// ponytail: fixed score margin; recalibrate from ambiguity reports if recall suffers.
const MIN_SCORE_GAP: f32 = 4.0;
/// Joint ranking retains margins up to four acceptance thresholds. Search
/// runners-up throughout that range rather than treating unsearched words as
/// evidence of strong confidence.
const CONFIDENCE_WINDOW: f32 = 4.0 * MIN_SCORE_GAP;
/// A wider candidate pool must not make the literal token less plausible solely
/// because more target words are admitted to the search.
const KEEP_ORIGINAL_MAX_RANK: u32 = 50_000;
/// Only the most frequent targets can displace an unranked dictionary word.
const UNATTESTED_MAX_RANK: u32 = 1_000;

/// Only reviewed three-letter transpositions bypass the default length guard.
pub(crate) fn is_reviewed_short_transposition(word: &str) -> bool {
    word.len() == 3
        && lexicon::reviewed_misspelling(word)
            .is_some_and(|target| typo_class(word, target) == Some(0))
}

/// Posterior score of a candidate: the channel cost of the slip plus the
/// improbability of the word, both as negative log probabilities, so lower is
/// better and `argmax P(c)·P(t|c)` becomes a plain sum.
///
/// Personal frequency reduces the score (makes the candidate more likely) for
/// words the user actually types.
fn score(cost: u32, rank: u32, word: &str) -> f32 {
    let base = cost as f32 + PRIOR_WEIGHT * (rank as f32 + PRIOR_SMOOTHING).ln();
    let boost = crate::personal::personal_boost(word);
    base - (boost - 1.0) * MAX_PERSONAL_DISCOUNT
}

/// Classify only unambiguous single slips: transposition, adjacent substitution,
/// or a missing letter. Multi-edit and non-English pairs never train these costs.
pub(crate) fn typo_class(typed: &str, corrected: &str) -> Option<usize> {
    if typed.is_empty()
        || corrected.is_empty()
        || !typed.bytes().all(|c| c.is_ascii_lowercase())
        || !corrected.bytes().all(|c| c.is_ascii_lowercase())
    {
        return None;
    }
    let (a, b) = (typed.as_bytes(), corrected.as_bytes());
    let prefix = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let (a, b) = (&a[prefix..], &b[prefix..]);
    if a.len() == b.len() {
        if a.len() >= 2 && a[0] == b[1] && a[1] == b[0] && a[2..] == b[2..] {
            return Some(0);
        }
        if !a.is_empty() && adjacent_cost(a[0], b[0]).is_some() && a[1..] == b[1..] {
            return Some(1);
        }
    } else if b.len() == a.len() + 1 && a == &b[1..] {
        return Some(2);
    }
    None
}

const MAX_TYPO_DISCOUNT: f32 = 15.0;

fn typo_discount(typed: &str, corrected: &str, counts: [u64; 3]) -> f32 {
    if counts == [0; 3] {
        return 0.0;
    }
    class_discount(typo_class(typed, corrected), counts)
}

// A single letter slip in a known negative contraction can otherwise leave
// only the corpus fragment ("wouldn") within reach of the ordinary search.
fn negative_contraction_with_slip(word: &str) -> Option<(&'static str, u32)> {
    if !word.ends_with("nt") && !word.ends_with("tn") {
        return None;
    }
    let mut repairs = lexicon::CONTRACTIONS
        .iter()
        .filter_map(|&(folded, target)| {
            if !target.ends_with("n't") {
                return None;
            }
            let cost = match typo_class(word, folded) {
                Some(0) => COST_TRANSPOSE,
                Some(2) if word.ends_with("nt") => {
                    let before_vowel = word
                        .bytes()
                        .zip(folded.bytes())
                        .take_while(|(a, b)| a == b)
                        .count();
                    if before_vowel < 2 || !b"aeiou".contains(&folded.as_bytes()[before_vowel]) {
                        return None;
                    }
                    COST_EDIT
                }
                _ => return None,
            };
            Some((folded, cost))
        });
    let repair = repairs.next()?;
    repairs.next().is_none().then_some(repair)
}

fn class_discount(class: Option<usize>, counts: [u64; 3]) -> f32 {
    class.map_or(0.0, |class| {
        if counts[class] < 2 {
            0.0
        } else {
            (counts[class] as f32 * 2.0).min(MAX_TYPO_DISCOUNT)
        }
    })
}

/// Conservative spelling fallbacks for completion share automatic edit/rank
/// gates, but expose close alternatives without deciding an ambiguous case.
/// Phrase evidence orders the list without the automatic near-tie restriction.
pub(crate) fn suggestions(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&crate::complete::PhraseContext>,
) -> Vec<String> {
    let cfg = Config::global();
    suggestions_with(word, dict, freq, context, &cfg)
}

fn suggestions_with(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&crate::complete::PhraseContext>,
    cfg: &Config,
) -> Vec<String> {
    if !cfg.automatic_spelling_enabled() || word.len() > MAX_LEN || dict.contains(word) {
        return Vec::new();
    }
    let (word, suffix) = if let Some((stem, suffix)) = crate::dictionary::english_form(word) {
        if dict.contains(stem) {
            return Vec::new();
        }
        (stem, Some(suffix))
    } else {
        (word, None)
    };
    let Some(budget) = budget_for(word, cfg.spell_min_len, cfg.spell_max_dist) else {
        return Vec::new();
    };
    let mut search = Search::new(word, budget, cfg.spell_max_rank.min(20_000));
    search.offers = Some(Vec::new());
    search.context = context;
    search.completion_suffix = suffix.map(|suffix| (suffix, freq, cfg.spell_max_rank));
    search.run(word, dict, freq);
    search
        .offers
        .unwrap_or_default()
        .into_iter()
        .map(|(_, _, mut word)| {
            word.push_str(suffix.unwrap_or_default());
            word
        })
        .collect()
}

/// An explicit correction request may reconsider dictionary words and short
/// inputs. Keep malformed tokens protected and bound the search independently
/// of the settings that govern unsolicited spelling changes.
pub(crate) fn correction_suggestions(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&crate::complete::PhraseContext>,
) -> Vec<String> {
    if word.len() > crate::types::MAX_WORD_KEYS {
        return Vec::new();
    }
    if let Some((target, _)) = lexicon::misplaced_apostrophe(word, dict, freq) {
        return vec![target.to_owned()];
    }
    if let Some((stem, suffix)) = crate::dictionary::english_form(word) {
        return correction_suggestions(stem, dict, freq, context)
            .into_iter()
            .map(|stem| format!("{stem}{suffix}"))
            .filter(|form| {
                form.len() <= crate::types::MAX_WORD_KEYS
                    && (lexicon::apostrophe_form_rank(form, dict, freq).is_some()
                        || (suffix == "'s"
                            && form
                                .strip_suffix(suffix)
                                .is_some_and(|stem| dict.contains(stem))))
            })
            .collect();
    }
    if !manual_eligible(word, 2) {
        return Vec::new();
    }
    let budget = if word.len() < DIST2_MIN_LEN { 2 } else { 3 } * COST_EDIT;
    let mut search = Search::new(word, budget, u32::MAX);
    search.offers = Some(Vec::new());
    search.manual = true;
    search.context = context;
    freq.for_each_with_prefix("", |candidate, rank| search.consider(candidate, rank, dict));
    // A dictionary-only single slip needs no corpus rank. Generate its small
    // edit ring instead of aligning against hundreds of thousands of entries.
    let mut consider = |bytes: &[u8]| {
        let candidate = std::str::from_utf8(bytes).expect("ASCII spelling candidate");
        if dict.contains(candidate) {
            search.consider(candidate, freq.rank(candidate).unwrap_or(100_000), dict);
        }
    };
    let mut edited = word.as_bytes().to_vec();
    for index in 0..word.len() {
        let original = edited.remove(index);
        consider(&edited);
        edited.insert(index, original);
        for letter in b'a'..=b'z' {
            edited[index] = letter;
            consider(&edited);
        }
        edited[index] = original;
        if index + 1 < edited.len() {
            edited.swap(index, index + 1);
            consider(&edited);
            edited.swap(index, index + 1);
        }
    }
    for index in 0..=word.len() {
        for letter in b'a'..=b'z' {
            edited.insert(index, letter);
            consider(&edited);
            edited.remove(index);
        }
    }
    // Longer dictionary-only repairs keep a narrow intact opening.
    if word.len() >= DIST2_MIN_LEN {
        dict.for_each_with_prefix(&word[..2], |candidate| {
            if manual_eligible(candidate, 1) {
                search.consider(candidate, freq.rank(candidate).unwrap_or(100_000), dict);
            }
        });
    }
    search.consider_derivatives(word, dict, freq);
    let mut offers = search.offers.unwrap_or_default();
    offers.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let preferred = lexicon::missing_apostrophe(word, dict, freq)
        .or_else(|| {
            let (folded, _) = negative_contraction_with_slip(word)?;
            lexicon::missing_apostrophe(folded, dict, freq)
        })
        .map(|(target, _)| target);
    preferred
        .into_iter()
        .map(str::to_owned)
        .chain(
            offers
                .into_iter()
                .map(|(_, _, word)| {
                    lexicon::missing_apostrophe(&word, dict, freq)
                        .map_or(word, |(target, _)| target.to_owned())
                })
                .filter(|word| preferred != Some(word.as_str())),
        )
        .collect()
}

/// Result and evidence from one spelling search. No diagnostic replay is needed.
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub text: String,
    pub score: f32,
    pub cost: u32,
    pub rank: u32,
}

impl Candidate {
    /// Stronger evidence is needed to change the sound of a capitalized
    /// token. Keep mechanical slips (including swaps and repeated keys)
    /// eligible.
    pub(crate) fn risks_name_change(&self, word: &str, uncommon: bool) -> bool {
        if word.len() < 5 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
            return false;
        }
        if word.bytes().filter(|&c| is_vowel(c)).nth(1).is_none() {
            return false;
        }
        // A single stray key near the beginning can cost more than one
        // edit after the position penalty. Keep that mechanical case.
        if self.cost > COST_EDIT {
            let shared = word
                .bytes()
                .zip(self.text.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            return word.len() != self.text.len() + 1
                || word.as_bytes()[shared + 1..] != self.text.as_bytes()[shared..];
        }
        // Changing a vowel can turn a name into an unrelated noun.
        // Also protect uncommon targets requiring a distant key even
        // when only the last consonant differs.
        if self.cost < COST_VOWEL || self.text.len() != word.len() {
            return false;
        }
        let differences = word.bytes().zip(self.text.bytes()).filter(|(a, b)| a != b);
        (uncommon
            && ((word.len() <= 6 && self.cost == COST_EDIT)
                || differences.clone().any(|(a, _)| is_vowel(a))))
            || (self.rank > UNATTESTED_MAX_RANK
                && differences.clone().all(|(a, b)| is_vowel(a) && is_vowel(b)))
    }

    pub(crate) fn weak_name_evidence(&self, word: &str) -> bool {
        // Even an inexpensive change of a single vowel can substitute
        // one name for another. The caller also requires a Hebrew match.
        if word.len() == self.text.len() {
            let mut edits = word.bytes().zip(self.text.bytes()).filter(|(a, b)| a != b);
            if edits
                .next()
                .is_some_and(|(a, b)| is_vowel(a) && is_vowel(b))
                && edits.next().is_none()
            {
                return true;
            }
        }
        self.cost >= COST_VOWEL
            && (self.text.len() >= word.len()
                || word
                    .bytes()
                    .zip(self.text.bytes())
                    .find(|(a, b)| a != b)
                    .is_some_and(|(a, _)| !is_vowel(a)))
    }
}

pub(crate) struct Assessment {
    pub correction: Option<String>,
    pub details: String,
    /// Preserve the best rejected candidate for bilingual ambiguity checks.
    pub best: Option<Candidate>,
    /// Minimum lead over keeping the original and the next candidate, in
    /// shared policy units: four means this language's acceptance threshold.
    pub lead: f32,
    /// Why this assessment left the text unchanged, if it got close enough to
    /// matter. Only a tag and score margin; never the word itself.
    pub(crate) abstain: Option<Abstain>,
}

impl Assessment {
    pub(crate) fn unchanged(reason: &str) -> Self {
        Self {
            correction: None,
            details: reason.into(),
            best: None,
            lead: 0.0,
            abstain: None,
        }
    }
}

/// Keeping the original is an action with its own evidence, not the absence of
/// a second dictionary candidate. These are cost scores, not probabilities.
fn keep_original(
    word: &str,
    dict: Dict,
    freq: Freq,
    budget: u32,
    max_rank: u32,
    phrase_evidence: bool,
) -> (f32, &'static str) {
    if let Some(rank) = freq.rank(word) {
        (
            score(COST_DOUBLE, rank, word),
            "the original is frequency-attested",
        )
    } else if dict.contains(word) {
        // Treat dictionary membership as evidence for keeping the spelling.
        // Use the same slip cost as an observed token and compare against
        // the weakest eligible target, independent of the user's rank limit.
        (
            score(COST_DOUBLE, UNATTESTED_MAX_RANK, word),
            "the original is an unranked dictionary word",
        )
    } else if let Some(rank) = lexicon::compound_rank(word, dict, freq) {
        (
            score(2 * COST_EDIT, rank, word),
            "both compound components are trusted",
        )
    } else if word.len() <= 4 && word.bytes().any(is_vowel) && !phrase_evidence {
        // Short unknown words are also names and handles. A common, cheap slip
        // can beat this score; a merely unique rare suggestion cannot.
        (
            score(COST_DOUBLE, 5_000, word),
            "short unknown token protection",
        )
    } else {
        (
            score(budget, max_rank.min(KEEP_ORIGINAL_MAX_RANK), word),
            "the configured edit and rank budget",
        )
    }
}

#[cfg(test)]
pub fn correct(word: &str, en_dict: Dict, en_freq: Freq) -> Option<String> {
    assess(word, en_dict, en_freq, None).correction
}

pub(crate) fn assess(
    word: &str,
    en_dict: Dict,
    en_freq: Freq,
    context: Option<&crate::complete::PhraseContext>,
) -> Assessment {
    assess_for_visible(word, word, en_dict, en_freq, context)
}

/// The layout reading supplies edit evidence; the visible source supplies the
/// contextual evidence for leaving the user's literal text unchanged.
pub(crate) fn assess_for_visible(
    word: &str,
    visible: &str,
    en_dict: Dict,
    en_freq: Freq,
    context: Option<&crate::complete::PhraseContext>,
) -> Assessment {
    let cfg = Config::global();
    if !cfg.spell_enabled {
        return Assessment::unchanged("English spelling is disabled.");
    }
    assess_with_visible_context(
        word,
        visible,
        en_dict,
        en_freq,
        cfg.spell_min_len,
        cfg.spell_max_rank,
        cfg.spell_max_dist,
        context,
    )
}

/// Core of [`correct`] with the tuning knobs passed in.
///
/// `max_dist` is an upper bound in whole edits (0 disables correction entirely);
/// the word's own length can lower it further — see [`budget_for`].
#[cfg(test)]
pub fn correct_with(
    word: &str,
    en_dict: Dict,
    en_freq: Freq,
    min_len: usize,
    max_rank: u32,
    max_dist: u8,
) -> Option<String> {
    assess_with(word, en_dict, en_freq, min_len, max_rank, max_dist).correction
}

#[cfg(test)]
fn assess_with(
    word: &str,
    en_dict: Dict,
    en_freq: Freq,
    min_len: usize,
    max_rank: u32,
    max_dist: u8,
) -> Assessment {
    assess_with_context(word, en_dict, en_freq, min_len, max_rank, max_dist, None)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn assess_with_context(
    word: &str,
    en_dict: Dict,
    en_freq: Freq,
    min_len: usize,
    max_rank: u32,
    max_dist: u8,
    context: Option<&crate::complete::PhraseContext>,
) -> Assessment {
    assess_with_visible_context(
        word, word, en_dict, en_freq, min_len, max_rank, max_dist, context,
    )
}

#[allow(clippy::too_many_arguments)]
fn assess_with_visible_context(
    word: &str,
    visible: &str,
    en_dict: Dict,
    en_freq: Freq,
    min_len: usize,
    max_rank: u32,
    max_dist: u8,
    context: Option<&crate::complete::PhraseContext>,
) -> Assessment {
    if let Some((stem, suffix)) =
        crate::dictionary::english_form(word).filter(|_| word.len() <= MAX_LEN)
    {
        if stem.len() < min_len {
            return Assessment::unchanged(
                "The apostrophe stem is shorter than the configured spelling minimum.",
            );
        }
        let folded = word.replace('\'', "");
        if (lexicon::reviewed_misspelling(stem).is_none()
            && (en_dict.contains(stem)
                || en_dict.contains(&folded)
                || en_freq
                    .rank(&folded)
                    .is_some_and(|rank| rank <= max_rank.min(20_000))))
            || crate::complete::ignored(stem)
            || crate::complete::learned(stem)
            || crate::complete::suppressed(stem)
        {
            return Assessment::unchanged(
                "Protected apostrophe form: recognized stem, folded word, or saved word rule.",
            );
        }
        let mut assessment = assess_with_visible_context(
            stem, visible, en_dict, en_freq, min_len, max_rank, max_dist, context,
        );
        let stem_accepted = assessment.correction.is_some();
        assessment.correction = assessment.correction.and_then(|corrected| {
            let form = format!("{corrected}{suffix}");
            lexicon::apostrophe_form_rank(&form, en_dict, en_freq)
                .filter(|rank| *rank <= max_rank)
                .map(|_| form)
        });
        assessment.best = assessment.best.and_then(|mut best| {
            let form = format!("{}{suffix}", best.text);
            lexicon::apostrophe_form_rank(&form, en_dict, en_freq)
                .filter(|rank| *rank <= max_rank)
                .map(|_| {
                    best.text = form;
                    best
                })
        });
        assessment.details.push_str(if stem_accepted && assessment.correction.is_none() {
            "\nThe corrected stem passed, but the complete apostrophe form failed the dictionary or frequency-rank gate."
        } else {
            "\nPreserved the apostrophe suffix and required dictionary and frequency evidence for the resulting form."
        });
        return assessment;
    }
    let min_len = if min_len <= crate::config::DEFAULT_SPELL_MIN_LEN
        && is_reviewed_short_transposition(word)
    {
        min_len.min(3)
    } else {
        min_len
    };
    let has_apostrophe = word.contains('\'');
    let letters = word.len() - usize::from(has_apostrophe);
    if max_dist > 0 && letters >= min_len && word.len() <= MAX_LEN {
        let (repair, cost, reason) = if has_apostrophe {
            (
                lexicon::misplaced_apostrophe(word, en_dict, en_freq),
                COST_TRANSPOSE,
                "Moved the misplaced apostrophe",
            )
        } else {
            (
                lexicon::missing_apostrophe(word, en_dict, en_freq),
                COST_EDIT,
                "Restored the missing apostrophe",
            )
        };
        if let Some((target, rank)) = repair.filter(|(_, rank)| *rank <= max_rank) {
            return Assessment {
                correction: Some(target.into()),
                details: format!("{reason} in {target} (frequency rank {rank})."),
                best: Some(Candidate {
                    text: target.into(),
                    score: score(cost, rank, target),
                    cost,
                    rank,
                }),
                lead: 16.0,
                abstain: None,
            };
        }
    }
    let Some(mut budget) = budget_for(word, min_len, max_dist) else {
        return Assessment::unchanged(if max_dist == 0 {
            "English spelling is disabled by the edit-distance limit."
        } else if word.len() < min_len {
            "The word is shorter than the configured spelling minimum."
        } else if word.len() > MAX_LEN {
            "The word exceeds the spelling length limit."
        } else {
            "Spelling requires lowercase English letters; digits and internal punctuation are protected."
        });
    };
    let mut max_rank = max_rank;
    // Layout dictionaries are intentionally permissive. Reviewed nonwords do
    // not become trusted spellings merely because an imported list contains them.
    let trust = lexicon::trust(word, en_dict, en_freq);
    match trust {
        lexicon::Trust::Technical | lexicon::Trust::Attested => {
            return Assessment::unchanged(
                "Protected dictionary word: attested frequency or curated technical term.",
            );
        }
        lexicon::Trust::ReviewedMisspelling(target) => {
            // A missing letter may put the typed form below a length boundary.
            // Reviewed targets can supply that boundary, but never exceed the
            // user's configured edit ceiling or relax the typed minimum length.
            let budget = budget.max(budget_for(&target, min_len, max_dist).unwrap_or(budget));
            let candidate = en_freq
                .rank(&target)
                .filter(|_| en_dict.contains(&target))
                .and_then(|rank| {
                    let cost =
                        Dp::default().distance(word.as_bytes(), target.as_bytes(), budget)?;
                    (rank <= rank_budget(cost, max_rank, word.len())).then(|| Candidate {
                        text: target.clone(),
                        score: score(cost, rank, &target),
                        cost,
                        rank,
                    })
                });
            return match candidate {
                Some(candidate) => Assessment {
                    correction: Some(candidate.text.clone()),
                    details: format!("Reviewed misspelling: {word} / {target}; dictionary membership does not confer spelling trust.\n  {target}: score {:.2}, edit cost {}, frequency rank {}.\nThe reviewed repair passed the configured length, edit, dictionary, and rank gates.", candidate.score, candidate.cost, candidate.rank),
                    best: Some(candidate),
                    lead: 16.0,
                    abstain: None,
                },
                None => Assessment::unchanged("The reviewed spelling repair failed the configured edit, dictionary, or frequency-rank gate."),
            };
        }
        lexicon::Trust::Unattested => {
            budget = budget.min(COST_VOWEL);
            max_rank = max_rank.min(UNATTESTED_MAX_RANK);
        }
        lexicon::Trust::Unknown => {}
    }
    // Not in the dictionary, but common enough in the corpus that people
    // clearly type it on purpose: names and internet spellings ("sami", "ori",
    // "alot"). The bar is the same `max_rank` used to accept a suggestion — a
    // token we would have been willing to *suggest* is not one to overwrite.
    // (The bound matters: the tail of the corpus is itself full of misspellings
    // — "adress", "goverment" — which are exactly what we are here to fix.)
    // Keep protection calibrated independently of the broader suggestion list.
    if en_freq
        .rank(word)
        .is_some_and(|rank| rank <= max_rank.min(20_000))
    {
        return Assessment::unchanged(
            "Protected frequent word or name, even though it is absent from the dictionary.",
        );
    }

    if let Some((folded, cost)) = negative_contraction_with_slip(word) {
        if let Some((target, rank)) = lexicon::missing_apostrophe(folded, en_dict, en_freq) {
            if max_dist < 2 || cost > budget || rank > max_rank {
                return Assessment::unchanged(
                    "The contraction repair exceeds the configured spelling limits.",
                );
            }
            return Assessment {
                correction: Some(target.to_owned()),
                details: format!("Repaired a letter slip and restored its apostrophe: {target} (frequency rank {rank})."),
                best: Some(Candidate { text: target.to_owned(), score: score(cost, rank, target), cost, rank }),
                lead: 16.0,
                abstain: None,
            };
        }
    }

    let configured_rank = max_rank;
    if word.len() < DIST3_MIN_LEN {
        max_rank = max_rank.min(20_000);
    }
    let mut search = Search::new(word, budget, max_rank);
    search.context = context;
    search.run(word, en_dict, en_freq);
    search.check_rare_swaps(word, en_dict, en_freq, configured_rank);

    // Apply the same bounded evidence before selecting any winner, including
    // a previously confident guess. Protection and search eligibility stay hard.
    let mut context_details = String::new();
    if let (Some(context), Some((_, _, _, winner))) = (
        context.filter(|context| context.previous_word().is_some()),
        search.best.as_ref(),
    ) {
        context_details = format!(
            "\nPhrase context reconsidered all eligible candidates before deciding; maximum context discount {:.2}.\nPrevious word: {:?}; context weight for {winner}: {:.2}; score discount: {:.2}.",
            context.max_context_discount(), context.previous_word().unwrap_or_default(), context.spelling_weight(winner), search.context_discount(winner)
        );
    }

    let Some((best_score, cost, rank, fixed)) = search.best else {
        let mut assessment = Assessment::unchanged(&format!(
            "No candidate passed the spelling gates (weighted edit budget {budget}, maximum frequency rank {max_rank}; speculative edits use tighter rank limits)."
        ));
        assessment.abstain = Some(Abstain {
            tag: "english_no_candidate",
            lead: None,
        });
        return assessment;
    };
    let minimum_gap = crate::intent::threshold("english", MIN_SCORE_GAP);
    let clear_gap = search
        .runner_up
        .as_ref()
        .is_none_or(|(second, ..)| second - best_score >= minimum_gap);
    let phrase_evidence = search
        .context
        .is_some_and(|context| context.boost(&fixed) >= 2.0);
    // For a short listed word, changing the consonants or their order
    // can turn an inflection into an unrelated word (juts / just). Keep
    // adjacent vowel slips and missing doubles eligible. A matching phrase
    // can provide the extra evidence that frequency alone cannot.
    let protect_short = trust == lexicon::Trust::Unattested
        && word.len() <= 4
        && word.len() == fixed.len()
        && !phrase_evidence
        && !(typo_class(word, &fixed) == Some(1)
            && word
                .bytes()
                .zip(fixed.bytes())
                .all(|(a, b)| a == b || (is_vowel(a) && is_vowel(b))));
    let (keep_score, keep_reason) = if protect_short {
        (
            score(0, UNATTESTED_MAX_RANK, word),
            "the original is a short unranked dictionary word",
        )
    } else {
        keep_original(word, en_dict, en_freq, budget, max_rank, phrase_evidence)
    };
    let keep_score =
        keep_score - context.map_or(0.0, |context| context.automatic_discount(visible));
    let mut scores = vec![keep_score, best_score];
    if let Some((second, ..)) = &search.runner_up {
        scores.push(*second);
    }
    let confident = crate::intent::select(&scores, minimum_gap) == Some(1);
    let lead = crate::intent::normalized_lead(&scores, 1, minimum_gap);
    let rank_evidence = if en_freq.rank(&fixed).is_some() {
        "frequency rank"
    } else {
        "inferred rank from a dictionary stem"
    };
    let mut details = format!(
        "Spelling candidates (lower score is better; scores are not confidence percentages):\n  {fixed}: score {best_score:.2}, edit cost {cost}, {rank_evidence} {rank}\nLimits: weighted edit budget {budget}, maximum frequency rank {max_rank}; speculative edits use tighter rank limits."
    );
    if let Some((second, second_cost, second_rank, word)) = search.runner_up {
        let rank_evidence = if en_freq.rank(&word).is_some() {
            "frequency rank"
        } else {
            "inferred rank from a dictionary stem"
        };
        details.push_str(&format!(
            "\nOther evaluated candidate: {word}: score {second:.2}, edit cost {second_cost}, {rank_evidence} {second_rank}\nScore gap: {:.2}; required minimum: {minimum_gap:.2}.", second - best_score
        ));
    } else {
        details.push_str("\nNo competing candidate was found within the confidence window.");
    }
    if search.max_rank > max_rank {
        details.push_str(&format!("\nChecked exact adjacent swaps through configured rank {configured_rank} before accepting a costly edit or dropping an inflection. Preserving a final s over its competing stem earns {MIN_SCORE_GAP:.2} points."));
    }
    details.push_str(&context_details);
    details.push_str(&format!(
        "\nKeep original: score {keep_score:.2} ({keep_reason}); replacement lead {:.2}; required minimum: {minimum_gap:.2}.", keep_score - best_score
    ));
    // The spelling search ranks the letters. Restoring punctuation in a
    // reviewed contraction is a separate change to that winning spelling.
    let contraction = lexicon::missing_apostrophe(&fixed, en_dict, en_freq);
    let fits_contraction = contraction.is_none() || (max_dist >= 2 && cost <= COST_EDIT);
    details.push_str(if confident {
        if !fits_contraction {
            "\nThe spelling plus missing apostrophe exceeds the contraction edit limit."
        } else if contraction.is_some() {
            "\nAccepted the best spelling candidate and restored its apostrophe."
        } else {
            "\nAccepted the best spelling candidate."
        }
    } else if !clear_gap {
        "\nLeft unchanged: the leading candidates are too close in score."
    } else {
        "\nLeft unchanged: the spelling candidate did not overcome keeping the original token."
    });
    let fixed = contraction.map_or(fixed, |(target, _)| target.to_owned());
    Assessment {
        correction: (confident && fits_contraction).then(|| fixed.clone()),
        details,
        best: Some(Candidate {
            text: fixed,
            score: best_score,
            cost,
            rank,
        }),
        lead,
        abstain: (!confident).then_some(Abstain {
            tag: if clear_gap {
                "english_keep_original"
            } else {
                "english_candidate_gap"
            },
            lead: Some(lead),
        }),
    }
}

/// A single speculative scan of the immutable English frequency list. No
/// personal words, phrase scores, settings-dependent decisions or plans are
/// cached. The exact spelling and search limits have to match at consumption.
pub(crate) struct Prepared {
    word: String,
    budget: u32,
    max_rank: u32,
    candidates: Vec<(&'static str, u32, u32)>,
}

impl Prepared {
    pub(crate) fn scan(
        word: String,
        config: &Config,
        cancelled: impl Fn() -> bool,
    ) -> Option<Self> {
        let budget = budget_for(&word, config.spell_min_len, config.spell_max_dist)?;
        let max_rank = if word.len() < DIST3_MIN_LEN {
            config.spell_max_rank.min(20_000)
        } else {
            config.spell_max_rank
        };
        let mut dp = Dp::default();
        let letters = Subsequence::new(&word);
        let mut candidates = Vec::new();
        let mut visited = 0usize;
        for opening in openings(&word) {
            let complete =
                crate::dictionary::en_freq().visit_prefix(opening.prefix(), |cand, rank| {
                    visited += 1;
                    if visited.is_multiple_of(128) && cancelled() {
                        return false;
                    }
                    if rank <= max_rank {
                        let limit = budget.min(cost_limit_for_rank(rank, max_rank, word.len()));
                        let bytes = cand.as_bytes();
                        if bytes.len().abs_diff(word.len()) as u32 * COST_DOUBLE <= limit
                            && letters.edit_bound(bytes, limit) <= limit
                        {
                            if let Some(cost) = dp.distance(word.as_bytes(), bytes, limit) {
                                candidates.push((cand, rank, cost));
                            }
                        }
                    }
                    true
                });
            if !complete {
                return None;
            }
        }
        Some(Self {
            word,
            budget,
            max_rank,
            candidates,
        })
    }
}

/// The best correction found so far, and everything needed to judge the next
/// candidate against it.
///
/// A struct rather than a pile of locals because candidates arrive from two
/// places now — the scan of the frequency list, and the handful of words a
/// mistyped opening could have been (see
/// [`consider_edited_openings`](Self::consider_edited_openings)) —
/// and both have to be scored and compared the same way.
struct Search<'a> {
    typed: &'a [u8],
    typed_letters: Subsequence,
    budget: u32,
    max_rank: u32,
    /// The alignment matrix, reused across every candidate of a whole search.
    dp: Dp,
    /// (score, cost, rank, word) — the score decides, the rest only makes ties
    /// deterministic.
    best: Option<(f32, u32, u32, String)>,
    runner_up: Option<(f32, u32, u32, String)>,
    offers: Option<Vec<(f32, u32, String)>>,
    /// Check the complete apostrophe form before it can take a suggestion slot.
    completion_suffix: Option<(&'a str, Freq, u32)>,
    manual_offers: HashSet<String>,
    /// Only the dedicated correction gesture bypasses automatic rank gates.
    manual: bool,
    context: Option<&'a crate::complete::PhraseContext>,
    typo_counts: [u64; 3],
}

impl<'a> Search<'a> {
    fn new(word: &'a str, budget: u32, max_rank: u32) -> Self {
        Self {
            typed: word.as_bytes(),
            typed_letters: Subsequence::new(word),
            budget,
            max_rank,
            dp: Dp::default(),
            best: None,
            runner_up: None,
            offers: None,
            completion_suffix: None,
            manual_offers: HashSet::new(),
            manual: false,
            context: None,
            typo_counts: crate::personal::typo_counts(),
        }
    }

    fn run(&mut self, word: &str, dict: Dict, freq: Freq) {
        let prepared = self
            .context
            .and_then(|c| c.prepared.as_deref())
            .filter(|scan| {
                self.offers.is_none()
                    && freq.bundled_english()
                    && scan.word == word
                    && scan.budget == self.budget
                    && scan.max_rank == self.max_rank
            });
        if let Some(scan) = prepared {
            for &(cand, rank, cost) in &scan.candidates {
                self.consider_cost(cand, rank, dict, Some(cost));
            }
        } else {
            for opening in openings(word) {
                freq.for_each_with_prefix(opening.prefix(), |cand, rank| {
                    self.consider(cand, rank, dict)
                });
            }
        }
        self.consider_derivatives(word, dict, freq);
        self.consider_edited_openings(dict, freq);
    }

    /// A short-word frequency cutoff can hide a much simpler explanation
    /// for a proposed rewrite. Only challenge a costly edit or the loss of
    /// an attested inflection. Never create a suggestion from an empty scan.
    fn check_rare_swaps(&mut self, word: &str, dict: Dict, freq: Freq, limit: u32) {
        if limit <= self.max_rank || !(DIST2_MIN_LEN..DIST3_MIN_LEN).contains(&word.len()) {
            return;
        }
        let Some((_, cost, _, winner)) = &self.best else {
            return;
        };
        let costly = *cost >= COST_EDIT;
        let inflection = winner.len() + 1 == word.len()
            && !word.ends_with('s')
            && word.as_bytes()[word.len() - 2] == b's';
        if !costly && !inflection {
            return;
        }

        let mut buffer = [0; DIST3_MIN_LEN];
        let bytes = &mut buffer[..word.len()];
        bytes.copy_from_slice(word.as_bytes());
        let usual_limit = self.max_rank;
        for i in 1..bytes.len() {
            bytes.swap(i - 1, i);
            let candidate = std::str::from_utf8(bytes).expect("ASCII spelling");
            let preserves_s = inflection
                && candidate
                    .strip_suffix('s')
                    .is_some_and(|stem| self.best.as_ref().is_some_and(|b| b.3 == stem));
            if costly || preserves_s {
                if let Some(rank) = freq
                    .rank(candidate)
                    .filter(|r| *r > usual_limit && *r <= limit)
                {
                    self.max_rank = limit;
                    self.score_candidate(
                        candidate,
                        rank,
                        dict,
                        None,
                        if preserves_s { MIN_SCORE_GAP } else { 0.0 },
                    );
                }
            }
            bytes.swap(i - 1, i);
        }
    }

    /// Cheap exact dictionary derivatives can be absent from the frequency
    /// sample. Check a missing suffix vowel, doubled letters and adjacent
    /// swaps using ranked stems before accepting a distant unrelated word.
    fn consider_derivatives(&mut self, word: &str, dict: Dict, freq: Freq) {
        if word.len() + 1 < morphology::MIN_DERIVED_WORD_LEN {
            return;
        }
        if word.len() < MAX_LEN {
            if let Some((noun, rank)) = morphology::missing_nominal_i(word, dict, freq) {
                self.consider(&noun, rank, dict);
            }
        }
        // For a costly winner, also check whether simply swapping two
        // letters yields a listed compound of two trusted words.
        let costly = self
            .best
            .as_ref()
            .is_some_and(|(_, cost, ..)| *cost > COST_EDIT);
        let mut consider = |bytes: &[u8]| {
            let candidate = std::str::from_utf8(bytes).expect("ASCII spelling candidate");
            let rank = morphology::english_derived_rank(candidate, dict, freq).or_else(|| {
                if costly
                    && candidate.len() == word.len()
                    && dict.contains(candidate)
                    && freq.rank(candidate).is_none()
                    && typo_class(word, candidate) == Some(0)
                {
                    return lexicon::compound_rank(candidate, dict, freq)
                        .map(|rank| rank.saturating_mul(4).max(10_000));
                }
                None
            });
            if let Some(rank) = rank {
                self.consider(candidate, rank, dict);
            }
        };
        let mut candidate = smallvec::SmallVec::<[u8; 32]>::from_slice(word.as_bytes());
        for index in 0..word.len() {
            candidate.insert(index, word.as_bytes()[index]);
            consider(&candidate);
            candidate.remove(index);
            if index + 1 < word.len() {
                candidate.swap(index, index + 1);
                consider(&candidate);
                candidate.swap(index, index + 1);
            }
            if index > 0 && candidate[index] == candidate[index - 1] {
                let letter = candidate.remove(index);
                consider(&candidate);
                candidate.insert(index, letter);
            }
        }
    }

    fn discount(&self, cand: &str) -> f32 {
        typo_discount(
            std::str::from_utf8(self.typed).unwrap_or_default(),
            cand,
            self.typo_counts,
        ) + self.context_discount(cand)
    }

    fn context_discount(&self, cand: &str) -> f32 {
        if self.offers.is_some() {
            20.0 * self
                .context
                .map_or(1.0, |context| context.offer_boost(cand))
                .ln() as f32
        } else {
            self.context
                .map_or(0.0, |context| context.automatic_discount(cand))
        }
    }

    /// Score one candidate and keep it if it beats what is already held.
    fn consider(&mut self, cand: &str, rank: u32, en_dict: Dict) {
        self.consider_cost(cand, rank, en_dict, None);
    }

    fn consider_cost(&mut self, cand: &str, rank: u32, en_dict: Dict, prepared: Option<u32>) {
        self.score_candidate(cand, rank, en_dict, prepared, 0.0);
    }

    fn score_candidate(
        &mut self,
        cand: &str,
        rank: u32,
        en_dict: Dict,
        prepared: Option<u32>,
        inflection_discount: f32,
    ) {
        // Cheap gates first: the whole point of scanning the list is that almost
        // every entry is thrown out before the matrix is touched.
        let cb = cand.as_bytes();
        let len_gap = cb.len().abs_diff(self.typed.len()) as u32 * COST_DOUBLE;
        if rank > self.max_rank || len_gap > self.budget {
            return;
        }
        // A rare word can qualify only through a cheap edit. Use that
        // ceiling before computing the subsequence, context and alignment.
        // Explicit spelling requests accept dictionary-only words at any rank.
        let budget = if self.manual {
            self.budget
        } else {
            self.budget
                .min(cost_limit_for_rank(rank, self.max_rank, self.typed.len()))
        };
        if len_gap > budget {
            return;
        }
        // Automatic scans already restrict openings. Only the unrestricted
        // manual scan benefits from checking the first letter per candidate.
        let lower_bound = len_gap.max(if self.manual {
            self.typed_letters.lower_bound(cb, budget)
        } else {
            self.typed_letters.edit_bound(cb, budget)
        });
        if lower_bound > budget {
            return;
        }
        if if self.manual {
            self.manual_offers.contains(cand)
        } else {
            self.offers
                .as_ref()
                .is_some_and(|offers| offers.iter().any(|(_, _, word)| word == cand))
        } {
            return;
        }
        if self
            .best
            .as_ref()
            .is_some_and(|(_, _, _, word)| word == cand)
        {
            return;
        }
        if self.manual && !manual_eligible(cand, 1) {
            return;
        }
        // Keep candidates close enough to the winner to establish ambiguity,
        // even when they cannot win themselves.
        let budget = if self.offers.is_some() {
            budget
        } else {
            self.best.as_ref().map_or(budget, |(best, ..)| {
                budget.min(
                    (best + CONFIDENCE_WINDOW - score(0, rank, cand)
                        + self.discount(cand)
                        + inflection_discount)
                        .ceil() as u32,
                )
            })
        };
        if lower_bound > budget {
            return;
        }
        let cost = match prepared {
            Some(cost) if cost <= budget => cost,
            Some(_) => return,
            None => {
                let Some(cost) = self.dp.distance(self.typed, cb, budget) else {
                    return;
                };
                cost
            }
        };
        if cost == 0 || (!self.manual && rank > rank_budget(cost, self.max_rank, self.typed.len()))
        {
            return;
        }
        let candidate = score(cost, rank, cand) - self.discount(cand) - inflection_discount;
        if lexicon::contraction_fragment(cand) {
            // A strong fragment can expose an ambiguous typo without being a
            // valid replacement or an option shown to the user.
            if self.offers.is_none()
                && lexicon::reviewed_misspelling(cand).is_none()
                && en_dict.contains(cand)
            {
                self.consider_runner_up((candidate, cost, rank, cand.to_owned()));
            }
            return;
        }
        if lexicon::reviewed_repair(cand, en_dict).is_some() {
            return;
        }
        if let Some(offers) = &mut self.offers {
            if en_dict.contains(cand)
                && self
                    .completion_suffix
                    .is_none_or(|(suffix, freq, max_rank)| {
                        lexicon::apostrophe_form_rank(&format!("{cand}{suffix}"), en_dict, freq)
                            .is_some_and(|rank| rank <= max_rank)
                    })
            {
                offers.push((candidate, rank, cand.to_owned()));
                if self.manual {
                    // Full correction pages can contain hundreds of offers.
                    self.manual_offers.insert(cand.to_owned());
                } else {
                    offers.sort_by(|a, b| {
                        a.0.total_cmp(&b.0)
                            .then_with(|| a.1.cmp(&b.1))
                            .then_with(|| a.2.cmp(&b.2))
                    });
                    offers.truncate(crate::complete::MAX_CANDIDATES);
                }
            }
            return;
        }
        let better = self
            .best
            .as_ref()
            .is_none_or(|(cur, cur_cost, cur_rank, _)| {
                (candidate, cost, rank) < (*cur, *cur_cost, *cur_rank)
            });
        // Only dictionary words may win or provide evidence of ambiguity.
        if en_dict.contains(cand) {
            if better {
                if let Some(previous) = self.best.take() {
                    self.consider_runner_up(previous);
                }
                self.best = Some((candidate, cost, rank, cand.to_string()));
            } else {
                self.consider_runner_up((candidate, cost, rank, cand.to_string()));
            }
        }
    }

    fn consider_runner_up(&mut self, candidate: (f32, u32, u32, String)) {
        if self.runner_up.as_ref().is_none_or(|current| {
            (candidate.0, candidate.1, candidate.2, &candidate.3)
                < (current.0, current.1, current.2, &current.3)
        }) {
            self.runner_up = Some(candidate);
        }
    }

    /// Search changed openings without requiring the next letters to be intact.
    /// Reject impossible letter counts before reading the candidate text.
    /// Survivors still pass both prefix alignments and the full channel.
    fn consider_edited_openings(&mut self, en_dict: Dict, en_freq: Freq) {
        if self.budget < 2 * COST_EDIT {
            return;
        }
        let discount = if Config::global().personal_enabled {
            MAX_PERSONAL_DISCOUNT + MAX_TYPO_DISCOUNT
        } else {
            0.0
        } + self
            .context
            .map_or(0.0, |context| context.max_context_discount());
        let budget = self.best.as_ref().map_or(self.budget, |(best, ..)| {
            self.budget.min(
                (best + CONFIDENCE_WINDOW + discount - PRIOR_WEIGHT * PRIOR_SMOOTHING.ln()).ceil()
                    as u32,
            )
        });
        if budget < COST_ADJACENT_ROW + COST_INITIAL {
            return;
        }
        // Other rules and transpositions were already scanned. Every remaining
        // changed opening pays at least a neighbouring-key edit plus the
        // initial surcharge, so its rank gate can run before the full matrix.
        let covered: Vec<_> = RULES
            .iter()
            .filter(|rule| self.typed.starts_with(rule.from.as_bytes()))
            .map(|rule| rule.to.as_bytes())
            .collect();
        let max_rank =
            (self.max_rank.min(30_000) / DIST2_RANK_FACTOR).max(self.max_rank / DIST3_RANK_FACTOR);
        let signature = crate::dictionary::signature::letters(self.typed);
        let limit = budget.saturating_sub(COST_INITIAL);
        let removals = (limit + self.typed_letters.removal_discount) / COST_DOUBLE;
        let insertions = (limit + self.typed_letters.insertion_discount) / COST_DOUBLE;
        let possible = |candidate: u64| {
            (signature & !candidate).count_ones() <= removals
                && (candidate & !signature).count_ones() <= insertions
        };
        en_freq.edited_openings(max_rank, possible, |cand, rank| {
            let bytes = cand.as_bytes();
            if bytes.len() < 3
                || bytes[0] == self.typed[0]
                || !bytes[..3].iter().all(u8::is_ascii_lowercase)
                || bytes.starts_with(&[self.typed[1], self.typed[0]])
                || covered.iter().any(|to| bytes.starts_with(to))
                || bytes.len().abs_diff(self.typed.len()) as u32 * COST_DOUBLE > budget
            {
                return;
            }
            // Swaps and block rules were covered above. Rotations were
            // scanned too, but can reappear here without an initial penalty.
            let rotation = rotations(&self.typed[..3])
                .iter()
                .any(|r| bytes.starts_with(r));
            let penalty = if rotation { 0 } else { COST_INITIAL };
            let limit = budget.min(cost_limit_for_rank(rank, self.max_rank, self.typed.len()));
            // Here we know the full opening, including rotation order.
            if self
                .typed_letters
                .edit_bound(bytes, limit.saturating_sub(penalty))
                + penalty
                <= limit
                && self
                    .dp
                    .align(self.typed, &bytes[..2], budget, true)
                    .is_some()
                && self
                    .dp
                    .align(self.typed, &bytes[..3], budget, true)
                    .is_some()
            {
                self.consider(cand, rank, en_dict);
            }
        });
    }
}

/// Use the entire known prefix so a swap or rotation visits only its own run.
#[derive(Clone, Copy)]
enum Opening {
    Kept([u8; 1]),
    Transposed([u8; 2]),
    Rotated([u8; 3]),
    Rule(&'static str),
}

impl Opening {
    fn prefix(&self) -> &str {
        let bytes: &[u8] = match self {
            Self::Kept(first) => first,
            Self::Transposed(pair) => pair,
            Self::Rotated(triple) => triple,
            Self::Rule(to) => return to,
        };
        std::str::from_utf8(bytes).expect("ASCII spelling opening")
    }
}

/// Other changed openings go through [`Search::consider_edited_openings`].
fn openings(word: &str) -> Vec<Opening> {
    let typed = word.as_bytes();
    let mut openings = vec![Opening::Kept([typed[0]])];
    if typed.len() >= 2 && typed[1] != typed[0] {
        openings.push(Opening::Transposed([typed[1], typed[0]]));
    }
    if typed.len() >= DIST2_MIN_LEN {
        for rotated in rotations(&typed[..3]) {
            if rotated[0] != typed[0] {
                openings.push(Opening::Rotated(rotated));
            }
        }
    }
    for rule in RULES {
        if word.starts_with(rule.from)
            && rule
                .to
                .as_bytes()
                .first()
                .is_some_and(|&first| first != typed[0])
        {
            openings.push(Opening::Rule(rule.to));
        }
    }
    openings
}

fn rotations(letters: &[u8]) -> [[u8; 3]; 2] {
    [
        [letters[1], letters[2], letters[0]],
        [letters[2], letters[0], letters[1]],
    ]
}

/// The channel-cost budget for `word`, or `None` if the word is not the kind of
/// token we are willing to rewrite at all: plain lowercase ASCII letters (no
/// digits — `a4` is an identifier, not a typo) and long enough that a one-letter
/// edit doesn't turn one word into an unrelated one.
///
/// The budget grows with length because the risk does not: a three-edit
/// neighbour of a four-letter word is a different word, while a three-edit
/// neighbour of an eleven-letter word is that word with a bad day.
fn budget_for(word: &str, min_len: usize, max_dist: u8) -> Option<u32> {
    if !eligible(word, min_len) {
        return None;
    }
    let by_length = if word.len() >= DIST3_MIN_LEN {
        3
    } else if word.len() >= DIST2_MIN_LEN {
        2
    } else {
        1
    };
    let edits = by_length.min(max_dist as u32);
    (edits > 0).then(|| {
        let budget = edits * COST_EDIT;
        if word.len() == DIST2_MIN_LEN {
            budget.min(CHEAPLY_EXPLAINED)
        } else {
            budget
        }
    })
}

/// Whether `word` is a token the speller may touch at all.
fn eligible(word: &str, min_len: usize) -> bool {
    !word.is_empty()
        && word.len() >= min_len
        && word.len() <= MAX_LEN
        && word.bytes().all(|b| b.is_ascii_lowercase())
}

/// Requested corrections can use the entire tracked word, with the same edit budget.
fn manual_eligible(word: &str, min_len: usize) -> bool {
    !word.is_empty()
        && word.len() >= min_len
        && word.len() <= crate::types::MAX_WORD_KEYS
        && word.bytes().all(|b| b.is_ascii_lowercase())
}

/// Worst frequency rank a suggestion of this channel cost may have. A candidate
/// that is only a slip away can be a fairly ordinary word; one that is three
/// edits away has to be one of the most common words in the language before we
/// believe it. This is a hard gate, separate from the prior in [`score`]: the
/// prior ranks what survives, this decides what is allowed to survive.
///
/// The halving at two edits is lifted for a correction that is both **long** and
/// **cheaply explained**, because those are two different things and the old
/// single step conflated them.
///
/// Length matters for the same reason it does in [`budget_for`]: two edits into
/// a five-letter word have changed nearly half of it and usually produce a
/// *different word*, while two edits into a ten-letter word have changed a fifth
/// and rarely reach more than one real candidate.
///
/// Length alone is not enough, though, and the real corpus says so plainly.
/// `occurance` → `occurrence` and `restaraunt` → `restraint` are both two edits
/// into a word of about ten letters, and the first is the correction everybody
/// wants while the second is a word nobody meant. What separates them is *what
/// the edits were*: `occurance` is a doubled letter and a known suffix confusion
/// (125, both of them things people systematically do), and `restraint` is
/// reached by rearranging letters that were not wrong (165). The channel cost
/// already measures exactly that, so it is what the loosening is conditioned on
/// — see [`CHEAPLY_EXPLAINED`].
///
/// Speculative two-edit targets retain the calibrated rank ceiling. The wider
/// suggestion list is available for one-edit and cheaply explained long words.
fn rank_budget(cost: u32, max_rank: u32, len: usize) -> u32 {
    if cost <= COST_EDIT {
        max_rank
    } else if cost <= 2 * COST_EDIT {
        if len >= LONG_ENOUGH_FOR_TWO && cost <= CHEAPLY_EXPLAINED {
            max_rank
        } else {
            max_rank.min(30_000) / DIST2_RANK_FACTOR
        }
    } else {
        max_rank / DIST3_RANK_FACTOR
    }
}

/// Upper bound only. With a large configured rank, three edits can have a
/// wider rank gate than two. Always check the actual cost with rank_budget.
fn cost_limit_for_rank(rank: u32, max_rank: u32, len: usize) -> u32 {
    if rank <= rank_budget(2 * COST_EDIT + 1, max_rank, len) {
        u32::MAX
    } else if rank <= rank_budget(2 * COST_EDIT, max_rank, len) {
        2 * COST_EDIT
    } else if len >= LONG_ENOUGH_FOR_TWO {
        CHEAPLY_EXPLAINED
    } else {
        COST_EDIT
    }
}

/// Length past which a two-edit correction stops being treated as speculative.
///
/// Two more than [`DIST2_MIN_LEN`], which is the shortest word allowed two edits
/// at all: right at that floor two edits are still a third of the word, and the
/// tighter rank budget is what stands between a name and a rewrite.
const LONG_ENOUGH_FOR_TWO: usize = 8;

/// Total channel cost past which two edits stop counting as cheaply explained.
///
/// One and a half plain edits. Under it, the two edits are the priced-down kind
/// — a dropped half of a double, a neighbouring key, a spelling confusion people
/// share — which is to say the word was typed by someone who knew it. Over it,
/// at least one of them was a change with nothing behind it, and a rare
/// candidate reached that way is far likelier to be a different word than a
/// badly typed one.
const CHEAPLY_EXPLAINED: u32 = 3 * COST_EDIT / 2;

/// Surcharge for an edit landing on typed position `i` — Brill and Moore's
/// conditioning on where in the word the slip happened, and what replaces the
/// old hard "never change the first letter" rule. A first-letter edit is not
/// forbidden now, merely expensive enough that it needs real evidence (a long
/// word, a cheap remainder, a common target) to pay for itself.
///
/// Rules are exempt — `ph` → `f` at the start of a word is not a slip, it is how
/// the writer thinks the word is spelled — and so are transpositions, which keep
/// every letter and only reorder them (`hte` → `the`).
fn position_penalty(i: usize) -> u32 {
    match i {
        0 => COST_INITIAL,
        1 => COST_SECOND,
        _ => 0,
    }
}

/// Bit-parallel longest common subsequence. Bit i is set when including
/// typed[i] increases the LCS length for this candidate prefix. Subtracting
/// the shifted row selects the first matching bit in each gap between ones.
/// Only the typed word has to fit in a machine word.
fn subsequence_step(row: u64, matches: u64) -> u64 {
    let union = row | matches;
    union & !union.wrapping_sub((row << 1) | 1)
}

struct Subsequence {
    positions: [u64; 26],
    len: u32,
    removal_discount: u32,
    insertion_discount: u32,
    // Bit sets of typed letters that need an ordinary edit when absent.
    ordinary: u32,
    full_cost: u32,
    discounted_by: [u32; 26],
    // First letters reachable without paying the initial position penalty.
    openings: u32,
    // Intended letters that can be matched or produced by a block rule.
    covered: u32,
    neighbors: u32,
}

impl Subsequence {
    fn from_letters(word: &str) -> Self {
        const { assert!(crate::types::MAX_WORD_KEYS <= 64 && MAX_LEN <= 64) }
        let mut positions = [0; 26];
        for (i, c) in word.bytes().enumerate() {
            positions[(c - b'a') as usize] |= 1u64 << i;
        }
        Self {
            positions,
            len: word.len() as u32,
            removal_discount: 0,
            insertion_discount: 0,
            ordinary: 0,
            full_cost: 0,
            discounted_by: [0; 26],
            openings: 0,
            covered: 0,
            neighbors: 0,
        }
    }

    fn new(word: &str) -> Self {
        let mut bound = Self::from_letters(word);
        for (i, c) in word.bytes().enumerate() {
            let bit = 1 << (c - b'a');
            // A match, swap or rotation can start with any of the first
            // three typed letters. Allow them regardless of the rest.
            if i < 3 {
                bound.openings |= bit;
            }
            bound.covered |= bit;
            let (row, diag) = ADJACENCY[(c - b'a') as usize];
            bound.neighbors |= row | diag;
            let cost = extra_cost(word.as_bytes(), i + 1);
            if cost > COST_DOUBLE {
                bound.ordinary |= bit;
            }
            if cost == COST_EDIT && i + 1 != word.len() {
                bound.full_cost |= bit;
            }
        }
        // Count every possible use of a cheap block substitution. Different
        // rules can overlap, which only makes the lower bound more generous.
        for rule in RULES {
            let occurrences = word.matches(rule.from).count() as u32;
            if occurrences == 0 {
                continue;
            }
            // Even the first output letter anywhere in the candidate
            // grants the entire block an exemption from the surcharge.
            let first = (rule.to.as_bytes()[0] - b'a') as usize;
            if word.starts_with(rule.from) {
                bound.openings |= 1 << first;
            }
            for c in rule.from.bytes() {
                bound.discounted_by[first] |= 1 << (c - b'a');
            }
            for c in rule.to.bytes() {
                bound.covered |= 1 << (c - b'a');
            }
            let common = Self::from_letters(rule.from).common(rule.to.as_bytes());
            let saving =
                |len: usize| ((len as u32 - common) * COST_DOUBLE).saturating_sub(rule.cost);
            bound.removal_discount += occurrences * saving(rule.from.len());
            bound.insertion_discount += occurrences * saving(rule.to.len());
        }
        bound
    }

    fn common(&self, candidate: &[u8]) -> u32 {
        let mut row = 0u64;
        for &c in candidate {
            let matches = if c.is_ascii_lowercase() {
                self.positions[(c - b'a') as usize]
            } else {
                0
            };
            row = subsequence_step(row, matches);
        }
        row.count_ones()
    }

    // Each ordinary edit, adjacent swap or three-letter rotation leaves
    // at most one unmatched letter on each side. Concatenating the matches
    // of any alignment gives a subsequence no longer than the LCS.
    #[cfg(test)]
    fn bound(&self, candidate: &[u8]) -> u32 {
        self.lower_bound(candidate, u32::MAX)
    }

    fn lower_bound(&self, candidate: &[u8], budget: u32) -> u32 {
        // Every other opening needs an ordinary insertion, deletion or
        // substitution at position zero. The subsequence prices letters
        // only, so this surcharge is independent of its edit bound.
        let initial = if candidate
            .first()
            .is_some_and(|&c| c.is_ascii_lowercase() && self.openings & (1 << (c - b'a')) == 0)
        {
            COST_INITIAL
        } else {
            0
        };
        initial + self.edit_bound(candidate, budget.saturating_sub(initial))
    }

    fn edit_bound(&self, candidate: &[u8], budget: u32) -> u32 {
        let common = self.common(candidate);
        let removed = (self.len - common) * COST_DOUBLE;
        let added = (candidate.len() as u32 - common) * COST_DOUBLE;
        let base = removed.saturating_sub(self.removal_discount);
        let insertion = added.saturating_sub(self.insertion_discount);
        let lower = base.max(insertion);
        if lower > budget {
            return lower;
        }
        // A letter missing everywhere cannot participate in a swap or
        // rotation. Charge one unavoidable edit per distinct absent letter
        // above the LCS floor. Credit even a distant occurrence of a
        // neighboring key. A terminal deletion may have the stray-key rate.
        let mut missing = self.ordinary;
        let mut adjacent = 0;
        let mut seen = 0;
        let mut repeated = 0;
        for &c in candidate.iter().filter(|c| c.is_ascii_lowercase()) {
            let index = (c - b'a') as usize;
            let bit = 1 << index;
            repeated |= seen & bit;
            seen |= bit;
            missing &= !(bit | self.discounted_by[index]);
            let (row, diag) = ADJACENCY[index];
            adjacent |= row | diag;
        }
        let distant = self.full_cost & missing & !adjacent;
        let vowels = b"aeiouy"
            .iter()
            .fold(0u32, |mask, c| mask | (1 << (c - b'a')));
        let surcharge = |absent: u32, far: u32| {
            absent.count_ones() * (COST_ADJACENT_ROW - COST_DOUBLE)
                + far.count_ones() * (COST_VOWEL - COST_ADJACENT_ROW)
                + (far & !vowels).count_ones() * (COST_EDIT - COST_VOWEL)
        };
        // A unique intended letter absent from the typed word cannot be a
        // dropped double. Exempt every possible rule output. A substitution
        // can explain both sides, so take the maximum, never their sum.
        let unique = seen & !repeated & !self.covered;
        (base + surcharge(missing, distant))
            .max(insertion + surcharge(unique, unique & !self.neighbors))
    }
}

const fn is_vowel(c: u8) -> bool {
    matches!(c, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

/// Position of `c` on a QWERTY keyboard as `(row, 2×column)`. The doubled
/// column lets the half-key stagger between rows be expressed in integers.
const fn qwerty_pos(c: u8) -> Option<(i32, i32)> {
    const ROWS: [&[u8]; 3] = [b"qwertyuiop", b"asdfghjkl;'", b"zxcvbnm,./"];
    let mut row = 0;
    while row < ROWS.len() {
        let mut col = 0;
        while col < ROWS[row].len() {
            if ROWS[row][col] == c {
                return Some((row as i32, col as i32 * 2 + row as i32));
            }
            col += 1;
        }
        row += 1;
    }
    None
}

/// Fixed QWERTY geometry. Build both spelling tables at compile time so
/// candidate scans never need to check for lazy initialization.
static ADJACENCY: [(u32, u32); 26] = {
    let mut masks = [(0, 0); 26];
    let mut a = 0;
    while a < 26 {
        let (row, col) = qwerty_pos(b'a' + a).unwrap();
        let mut b = 0;
        while b < 26 {
            let (other_row, other_col) = qwerty_pos(b'a' + b).unwrap();
            if a != b && col.abs_diff(other_col) <= 2 {
                match row.abs_diff(other_row) {
                    0 => masks[a as usize].0 |= 1 << b,
                    1 => masks[a as usize].1 |= 1 << b,
                    _ => {}
                }
            }
            b += 1;
        }
        a += 1;
    }
    masks
};

/// What typing `b` instead of `a` would cost as a finger slip, or `None` if the
/// two keys are nowhere near each other and one cannot explain the other.
const fn adjacent_cost(a: u8, b: u8) -> Option<u32> {
    if !a.is_ascii_lowercase() || !b.is_ascii_lowercase() {
        return None;
    }
    let (row, diag) = ADJACENCY[(a - b'a') as usize];
    let bit = 1 << (b - b'a');
    if row & bit != 0 {
        Some(COST_ADJACENT_ROW)
    } else if diag & bit != 0 {
        Some(COST_ADJACENT_DIAG)
    } else {
        None
    }
}

/// Whether two letters are neighbouring keys — the substitution a hurrying hand
/// actually makes.
fn adjacent(a: u8, b: u8) -> bool {
    adjacent_cost(a, b).is_some()
}

/// One byte per pair. Every cell of the alignment matrix uses this lookup.
static SUBSTITUTIONS: [[u8; 26]; 26] = {
    const { assert!(COST_EDIT <= u8::MAX as u32) }
    let mut table = [[0; 26]; 26];
    let mut i = 0;
    while i < 26 * 26 {
        let (a, b) = (i / 26, i % 26);
        let (x, y) = (b'a' + a as u8, b'a' + b as u8);
        table[a][b] = if x == y {
            0
        } else if let Some(slip) = adjacent_cost(x, y) {
            slip as u8
        } else if is_vowel(x) && is_vowel(y) {
            COST_VOWEL as u8
        } else {
            COST_EDIT as u8
        };
        i += 1;
    }
    table
};

/// Cost of typing `y` where `x` was meant.
fn sub_cost(x: u8, y: u8) -> u32 {
    if !x.is_ascii_lowercase() || !y.is_ascii_lowercase() {
        return if x == y { 0 } else { COST_EDIT };
    }
    SUBSTITUTIONS[(x - b'a') as usize][(y - b'a') as usize] as u32
}

/// Cost of the intended word having a letter at `w[i - 1]` that never got
/// typed. Dropping one half of a double letter is a slip of timing; dropping a
/// letter that stands alone is a misspelling.
///
/// Deliberately says nothing about the keyboard: adjacency explains keys that
/// were *hit*, and there is no sense in which a letter is missing because of
/// where its key sits.
fn missing_cost(w: &[u8], i: usize) -> u32 {
    let c = w[i - 1];
    let doubled = (i >= 2 && w[i - 2] == c) || (i < w.len() && w[i] == c);
    if doubled {
        COST_DOUBLE
    } else {
        COST_EDIT
    }
}

/// Cost of the typed word carrying an extra `w[i - 1]` the intended word does
/// not have — and the other half of the asymmetry with [`missing_cost`].
///
/// An extra letter has two innocent explanations and one guilty one. It can be
/// half of a double typed twice; it can be a neighbouring key the hand caught
/// on the way past, which is what the keyboard geometry is for; or the writer
/// put a letter there because they thought it belonged, which is a misspelling
/// and pays the full edit. Telling the three apart is most of the value of
/// knowing where the keys are: `mnake` and `amke` are both one edit from
/// `make` by letter count, but only one of them is a hand missing.
fn extra_cost(w: &[u8], i: usize) -> u32 {
    let c = w[i - 1];
    let before = (i >= 2).then(|| w[i - 2]);
    let after = w.get(i).copied();
    if before == Some(c) || after == Some(c) {
        COST_DOUBLE
    } else if [before, after]
        .into_iter()
        .flatten()
        .any(|n| adjacent(n, c))
    {
        COST_STRAY_KEY
    } else {
        COST_EDIT
    }
}

/// Scratch matrix, reused across candidates so a scan of the frequency list
/// allocates a handful of times rather than thousands.
#[derive(Default)]
struct Dp {
    cells: Vec<u32>,
    /// `extra_cost` for each position of the typed word, computed once per
    /// search instead of once per candidate. It depends only on the typed word,
    /// which is the same for every one of the thousands of candidates in a
    /// scan — and the deletion cell is on the hot path, where two adjacency
    /// lookups per cell were costing ~10% of the whole correction.
    extra: Vec<u32>,
    typed: Vec<u8>,
    /// Rules whose typed side actually matches at each row, cached with `extra`.
    row_rules: Vec<&'static rules::Rule>,
    rule_ends: Vec<usize>,
}

impl Dp {
    fn prepare(&mut self, typed: &[u8]) {
        if self.typed == typed {
            return;
        }
        self.typed.clear();
        self.typed.extend_from_slice(typed);
        self.extra.clear();
        self.extra.push(0); // unused: positions are 1-based here
        self.extra
            .extend((1..=typed.len()).map(|i| extra_cost(typed, i)));
        self.row_rules.clear();
        self.rule_ends.clear();
        self.rule_ends.push(0);
        let index = rules_by_last_byte();
        for i in 1..=typed.len() {
            self.row_rules.extend(
                index[(typed[i - 1] - b'a') as usize]
                    .iter()
                    .copied()
                    .filter(|rule| {
                        i >= rule.from.len()
                            && &typed[i - rule.from.len()..i] == rule.from.as_bytes()
                    }),
            );
            self.rule_ends.push(self.row_rules.len());
        }
    }

    /// Channel cost of the typed word `a` having come out of the intended word
    /// `b` — a weighted Damerau-Levenshtein alignment extended with the
    /// [`RULES`] block edits and [`position_penalty`] — or `None` once every
    /// alignment in flight has already exceeded `budget`.
    ///
    /// The early bail is what makes scanning the frequency list cheap: for most
    /// entries the whole row goes over budget within a couple of letters and the
    /// rest of the matrix is never computed.
    fn distance(&mut self, a: &[u8], b: &[u8], budget: u32) -> Option<u32> {
        let cost = self.align(a, b, budget, false);
        // A single stray final key after an otherwise exact word is a timing
        // slip. Discount only that complete alignment: extending the discount
        // to multiple deletions can turn names such as "yarden" into "yard".
        // Short bases remain protected from shortening unknown initialisms.
        if b.len() >= crate::config::DEFAULT_SPELL_MIN_LEN
            && a.len() == b.len() + 1
            && a.starts_with(b)
        {
            let extra = extra_cost(a, a.len()).min(COST_STRAY_KEY);
            if extra <= budget {
                return Some(cost.map_or(extra, |cost| cost.min(extra)));
            }
        }
        cost
    }

    /// Prefix searches may stop before consuming all typed letters. Rules and
    /// transpositions may also cross the candidate prefix boundary, so their
    /// partial output is admitted at its full cost rather than priced as a
    /// different edit. This is optimistic; the complete alignment decides.
    fn align(&mut self, a: &[u8], b: &[u8], budget: u32, prefix: bool) -> Option<u32> {
        let (n, m) = (a.len(), b.len());
        // Each unit of length change costs at least COST_DOUBLE, including
        // block edits. Reserve the length difference first. Every excursion
        // beyond the two endpoint diagonals must also pay to come back.
        // A prefix may finish on any row, so it has no fixed end diagonal.
        let (below, above) = if prefix {
            (n, m)
        } else {
            let steps = (budget / COST_DOUBLE) as usize;
            let spare = steps.checked_sub(n.abs_diff(m))? / 2;
            (n.saturating_sub(m) + spare, m.saturating_sub(n) + spare)
        };
        let width = m + 1;
        // Rules look back up to MAX_RULE_LEN rows and columns, so the whole
        // matrix stays addressable. A jump outside the band must never read
        // a cheap path left by a previous candidate.
        if self.cells.len() < width * (n + 1) {
            self.cells.resize(width * (n + 1), 0);
        }
        if below < n || above < m {
            self.cells[..width * (n + 1)].fill(u32::MAX);
        }
        let at = |i: usize, j: usize| i * width + j;

        self.prepare(a);

        self.cells[0] = 0;
        for j in 1..=m.min(above) {
            // Turning the empty prefix of `a` into `b[..j]` is all insertions,
            // every one of them at the start of the typed word.
            self.cells[j] = self.cells[j - 1]
                .saturating_add(if prefix && j == m {
                    COST_DOUBLE
                } else {
                    missing_cost(b, j)
                })
                .saturating_add(position_penalty(0));
        }

        if prefix && self.cells[m] <= budget {
            return Some(self.cells[m]);
        }

        // Minima of the last few rows. Bailing on a single over-budget row
        // would be wrong: a transposition reaches back two rows and a rule up
        // to `MAX_RULE_LEN`, so a row that looks hopeless can still be jumped
        // over — which is exactly what happens to a transposed opening, whose
        // first rows carry the position penalty the transposition itself is
        // exempt from. Only when *every* row still in reach is over budget can
        // nothing below it come in under.
        let mut recent = [0u32; LOOKBACK];
        for i in 1..=n {
            let mut row_min = u32::MAX;
            for j in i.saturating_sub(below)..=m.min(i + above) {
                let mut best = if j == 0 {
                    // All deletions: the typed word has a prefix the intended
                    // word doesn't.
                    self.cells[at(i - 1, 0)]
                        .saturating_add(self.extra[i])
                        .saturating_add(position_penalty(i - 1))
                } else {
                    // `a` is what was typed and `b` what was meant, so the two
                    // directions are not the same event: a letter only in `b`
                    // was dropped, one only in `a` was added — and only the
                    // second can be explained by where the keys are.
                    let insertion = self.cells[at(i, j - 1)]
                        .saturating_add(if prefix && j == m {
                            COST_DOUBLE
                        } else {
                            missing_cost(b, j)
                        })
                        .saturating_add(position_penalty(i));
                    let deletion = self.cells[at(i - 1, j)]
                        .saturating_add(self.extra[i])
                        .saturating_add(position_penalty(i - 1));
                    let substitution = self.cells[at(i - 1, j - 1)]
                        .saturating_add(sub_cost(a[i - 1], b[j - 1]))
                        .saturating_add(if a[i - 1] == b[j - 1] {
                            0
                        } else {
                            position_penalty(i - 1)
                        });
                    let mut best = insertion.min(deletion).min(substitution);
                    // A transposition keeps every letter and only reorders
                    // them, so it carries no position penalty — which is what
                    // keeps "hte" → "the" cheap.
                    if i >= 2 && j >= 2 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                        best =
                            best.min(self.cells[at(i - 2, j - 2)].saturating_add(COST_TRANSPOSE));
                    }
                    if prefix && j == m && i >= 2 && a[i - 1] == b[j - 1] {
                        best =
                            best.min(self.cells[at(i - 2, j - 1)].saturating_add(COST_TRANSPOSE));
                    }
                    if i >= 3 {
                        for rotated in rotations(&a[i - 3..i]) {
                            let lengths = if prefix && j == m {
                                1..=3.min(j)
                            } else {
                                3..=3
                            };
                            for length in lengths {
                                if j >= length && b[j - length..j] == rotated[..length] {
                                    best = best.min(
                                        self.cells[at(i - 3, j - length)]
                                            .saturating_add(COST_ROTATE),
                                    );
                                }
                            }
                        }
                    }
                    best
                };

                // Brill–Moore block edits: one event covering several letters
                // on each side. The matching typed sides were prepared once
                // for this word; only the candidate side varies between cells.
                for rule in &self.row_rules[self.rule_ends[i - 1]..self.rule_ends[i]] {
                    let (fl, tl) = (rule.from.len(), rule.to.len());
                    let lengths = if prefix && j == m {
                        1..=tl.min(j)
                    } else {
                        tl..=tl
                    };
                    for tl in lengths {
                        if j >= tl && b[j - tl..j] == rule.to.as_bytes()[..tl] {
                            best =
                                best.min(self.cells[at(i - fl, j - tl)].saturating_add(rule.cost));
                        }
                    }
                }

                self.cells[at(i, j)] = best;
                if prefix && j == m && best <= budget {
                    return Some(best);
                }
                row_min = row_min.min(best);
            }
            recent[i % LOOKBACK] = row_min;
            if recent.iter().all(|&min| min > budget) {
                return None;
            }
        }

        let total = self.cells[at(n, m)];
        (total <= budget).then_some(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_spelling_reaches_long_words_without_relaxing_automatic_limits() {
        let target = "electroencephalographically";
        let d = Dict::of(&[target]);
        let typed = target.replacen("graph", "garph", 1);
        assert!(correction_suggestions(&typed, d, Freq::EMPTY, None).contains(&target.to_owned()));
        assert_eq!(correct_with(&typed, d, Freq::EMPTY, 4, 50_000, 3), None);
        let target = "a".repeat(crate::types::MAX_WORD_KEYS);
        let d = Dict::of(&[&target]);
        let typed = format!("{}b", &target[..target.len() - 1]);
        assert!(correction_suggestions(&typed, d, Freq::EMPTY, None).contains(&target));
        assert!(correction_suggestions(&format!("{typed}b"), d, Freq::EMPTY, None).is_empty());
    }

    #[test]
    fn explicit_correction_reaches_unranked_words_and_all_pages() {
        let d = Dict::of(&[
            "cat",
            "bat",
            "hat",
            "mat",
            "pat",
            "rat",
            "sat",
            "vat",
            "quizzical",
        ]);
        let offers = correction_suggestions("zat", d, Freq::EMPTY, None);
        for expected in ["cat", "bat", "hat", "mat", "pat", "rat", "sat", "vat"] {
            assert!(
                offers.iter().any(|word| word == expected),
                "{expected}: {offers:?}"
            );
        }
        for typed in [
            "quizzicla",
            "quizzicall",
            "quizzicl",
            "quizzicxl",
            "quizzicla's",
        ] {
            let expected = if typed.ends_with("'s") {
                "quizzical's"
            } else {
                "quizzical"
            };
            assert!(
                correction_suggestions(typed, d, Freq::EMPTY, None)
                    .iter()
                    .any(|word| word == expected),
                "{typed}"
            );
            assert_eq!(correct_with(typed, d, Freq::EMPTY, 4, 50_000, 3), None);
        }
    }

    #[test]
    fn zero_minimum_length_still_rejects_an_empty_word() {
        assert_eq!(
            correct_with("", Dict::new("hello"), Freq::of(&[("hello", 0)]), 0, 100, 3),
            None
        );
    }

    #[test]
    fn keeping_an_unknown_token_competes_even_with_a_unique_candidate() {
        let d = Dict::of(&["aunt"]);
        let f = Freq::of(&[("aunt", 100)]);
        let guarded = assess_with("auno", d, f, 4, 50_000, 3);
        assert_eq!(guarded.correction, None);
        assert_eq!(guarded.best.unwrap().text, "aunt");
        assert!(guarded.details.contains("Keep original:"));
        assert_eq!(correction_suggestions("auno", d, f, None), ["aunt"]);

        let guarded = assess_with(
            "selin",
            Dict::of(&["selina"]),
            Freq::of(&[("selin", 30_000), ("selina", 15_000)]),
            4,
            50_000,
            3,
        );
        assert_eq!(guarded.correction, None);
        assert_eq!(guarded.best.unwrap().text, "selina");
        assert!(guarded.details.contains("original is frequency-attested"));

        let guarded = assess_with(
            "cloudforge",
            Dict::of(&["cloud", "forge", "cloudfront"]),
            Freq::of(&[("cloud", 500), ("forge", 2_000), ("cloudfront", 100)]),
            4,
            50_000,
            3,
        );
        assert_eq!(guarded.correction, None);
        assert_eq!(guarded.best.unwrap().text, "cloudfront");
        assert!(guarded.details.contains("compound components are trusted"));
    }

    #[test]
    fn reviewed_nonwords_do_not_inherit_dictionary_or_frequency_protection() {
        for (typed, corrected) in [
            ("enviroment", "environment"),
            ("priviledge", "privilege"),
            ("succesful", "successful"),
        ] {
            let d = Dict::of(&[typed, corrected]);
            let f = Freq::of(&[(typed, 100), (corrected, 12_000)]);
            let assessment = assess_with(typed, d, f, 4, 50_000, 1);
            assert_eq!(
                assessment.correction.as_deref(),
                Some(corrected),
                "{}",
                assessment.details
            );
            assert!(assessment.details.contains("Reviewed misspelling"));
            assert_eq!(correct_with(typed, d, f, typed.len() + 1, 50_000, 1), None);
            assert_eq!(correct_with(typed, d, f, 4, 11_999, 1), None);
            assert_eq!(correct_with(typed, d, f, 4, 50_000, 0), None);
            assert_eq!(
                correct_with(typed, Dict::of(&[typed]), f, 4, 50_000, 1),
                None
            );
        }
        let d = Dict::of(&["enviroment", "environment", "calender", "calendar"]);
        let f = Freq::of(&[("environment", 3_000), ("calendar", 6_000)]);
        assert_eq!(
            correct_with("enviroment's", d, f, 4, 50_000, 1).as_deref(),
            Some("environment's")
        );
        assert_eq!(
            correct_with("calender", d, f, 4, 50_000, 3),
            None,
            "a rare valid word is not a reviewed nonword"
        );
    }

    #[test]
    fn spelling_a_contraction_preserves_its_apostrophe_and_edit_limit() {
        let dict = Dict::of(&["did", "didnt"]);
        let freq = Freq::of(&[("did", 100), ("didnt", 1_000)]);
        assert_eq!(
            correct_with("dindt", dict, freq, 4, 50_000, 2).as_deref(),
            Some("didn't")
        );
        assert_eq!(correct_with("dindt", dict, freq, 4, 50_000, 1), None);
        assert_eq!(
            correct_with("didnt", dict, freq, 4, 50_000, 1).as_deref(),
            Some("didn't")
        );
        let offers = correction_suggestions("dindt", dict, freq, None);
        assert!(offers.iter().any(|offer| offer == "didn't"));
        assert!(!offers.iter().any(|offer| offer == "didnt"));
    }

    #[test]
    fn misplaced_apostrophes_require_ranked_contractions_and_one_edit() {
        let dict = Dict::of(&["did", "didnt", "cant", "wont"]);
        let freq = Freq::of(&[("didnt", 100), ("cant", 120), ("wont", 140)]);
        let typed = "did'nt";
        assert_eq!(
            correct_with(typed, dict, freq, 4, 100, 1).as_deref(),
            Some("didn't")
        );
        assert_eq!(correction_suggestions(typed, dict, freq, None), ["didn't"]);
        for (minimum, rank, edits) in [(6, 100, 1), (4, 99, 1), (4, 100, 0)] {
            assert_eq!(correct_with(typed, dict, freq, minimum, rank, edits), None);
        }
        for word in ["di'dnt", "did''nt", "didn't", "cant", "wont"] {
            assert_eq!(correct_with(word, dict, freq, 4, 200, 1), None, "{word}");
        }
    }

    #[test]
    fn negative_contractions_use_reviewed_forms_instead_of_corpus_fragments() {
        let dict = Dict::of(&["did", "didn", "have", "haven", "haunt", "would", "wouldn"]);
        let freq = Freq::of(&[
            ("didn", 104),
            ("wouldn", 275),
            ("haven", 304),
            ("haunt", 8_652),
            ("havent", 29_535),
            ("wouldnt", 35_707),
        ]);
        for (typed, target) in [
            ("didtn", "didn't"),
            ("havnt", "haven't"),
            ("wuoldnt", "wouldn't"),
        ] {
            assert_eq!(
                correct_with(typed, dict, freq, 4, 50_000, 2).as_deref(),
                Some(target)
            );
            assert_eq!(correct_with(typed, dict, freq, 4, 50_000, 1), None);
            let offers = correction_suggestions(typed, dict, freq, None);
            assert_eq!(offers.first().map(String::as_str), Some(target));
            assert_eq!(
                offers.iter().filter(|word| word.as_str() == target).count(),
                1
            );
            assert!(!offers
                .iter()
                .any(|word| lexicon::contraction_fragment(word)));
        }
        assert_eq!(correct_with("wuoldnt", dict, freq, 4, 20_000, 2), None);
        assert_eq!(correct_with("haven", dict, freq, 4, 50_000, 2), None);
    }

    #[test]
    fn reviewed_short_transpositions_keep_settings_and_dictionary_gates() {
        let d = Dict::of(&["the"]);
        let f = Freq::of(&[("the", 2)]);
        for typed in ["teh", "hte"] {
            assert_eq!(
                correct_with(typed, d, f, 4, 50_000, 1).as_deref(),
                Some("the")
            );
            assert_eq!(correct_with(typed, d, f, 5, 50_000, 3), None);
            assert_eq!(correct_with(typed, d, f, 4, 50_000, 0), None);
            assert_eq!(correct_with(typed, d, f, 4, 1, 3), None);
            assert_eq!(correct_with(typed, Dict::of(&[]), f, 4, 50_000, 3), None);
        }
        for word in ["nad", "adn", "yeh", "idk", "brb"] {
            assert_eq!(correct_with(word, d, f, 4, 50_000, 3), None, "{word}");
        }
    }

    #[test]
    fn reviewed_inflections_require_dictionary_rank_and_edit_evidence() {
        for (typed, corrected) in [
            ("seperated", "separated"),
            ("accomodating", "accommodating"),
            ("committments", "commitments"),
            ("langauges", "languages"),
        ] {
            let d = Dict::of(&[typed, corrected]);
            let f = Freq::of(&[(typed, 100), (corrected, 500)]);
            assert_eq!(
                correct_with(typed, d, f, 4, 50_000, 3).as_deref(),
                Some(corrected),
                "{typed}"
            );
            assert_eq!(correct_with(typed, d, f, 4, 499, 3), None);
            assert_eq!(
                correct_with(typed, Dict::of(&[typed]), f, 4, 50_000, 3),
                None
            );
            assert_eq!(correct_with(typed, d, Freq::EMPTY, 4, 50_000, 3), None);
            assert_eq!(correct_with(typed, d, f, 4, 50_000, 0), None);
        }
    }

    #[test]
    fn a_missing_suffix_vowel_requires_dictionary_and_verb_evidence() {
        for (typed, noun, verb, past) in [
            ("revocaton", "revocation", "revoke", "revoked"),
            ("stabilizaton", "stabilization", "stabilize", "stabilized"),
            ("simplificaton", "simplification", "simplify", "simplified"),
            ("activaton", "activation", "activate", "activated"),
        ] {
            let f = freq(&[(verb, 20_000)]);
            let d = dict(&[noun, verb, past]);
            assert_eq!(fix(typed, d, f).as_deref(), Some(noun));
            assert_eq!(correct_with(typed, d, f, 4, 59_999, 3), None);
            assert_eq!(fix(typed, dict(&[noun, verb]), f), None);
            assert_eq!(fix(typed, dict(&[noun, past]), f), None);
            assert_eq!(fix(typed, dict(&[verb, past]), f), None);
            assert_eq!(fix(typed, d, freq(&[(noun, 80_000), (verb, 20_000)])), None);
        }
    }

    #[test]
    fn unranked_derivatives_need_a_cheap_edit_and_an_attested_dictionary_stem() {
        let d = Dict::of(&["spelling", "misspelling", "missing"]);
        let f = Freq::of(&[("spelling", 9_938), ("missing", 728)]);
        let result = assess_with("mispelling", d, f, 4, 50_000, 3);
        assert_eq!(
            result.correction.as_deref(),
            Some("misspelling"),
            "{}",
            result.details
        );
        assert!(result.details.contains("inferred rank"));
        assert_eq!(
            correction_suggestions("mispelling", d, f, None)[0],
            "misspelling"
        );
        assert_eq!(correct_with("mispelling", d, f, 4, 20_000, 1), None);
        assert_eq!(
            correct_with("mispelling", d, Freq::EMPTY, 4, 50_000, 3),
            None
        );
        assert_eq!(
            correct_with("mispelling", Dict::of(&["misspelling"]), f, 4, 50_000, 3),
            None
        );
        assert_eq!(
            correct_with("mispelling", d, f, 4, 50_000, 1).as_deref(),
            Some("misspelling")
        );

        // Two equally supported derivatives remain ambiguous.
        let d = Dict::of(&["abcdde", "abdced", "unabcdde", "unabdced"]);
        let f = Freq::of(&[("abcdde", 100), ("abdced", 100)]);
        assert_eq!(correct_with("unabdcde", d, f, 4, 50_000, 3), None);
    }

    fn dict(words: &[&str]) -> Dict {
        Dict::of(words)
    }

    fn freq(entries: &[(&str, u32)]) -> Freq {
        Freq::of(entries)
    }

    /// Defaults matching `Config::from_env`, so the tests exercise shipped
    /// behaviour rather than a hand-tuned configuration.
    fn fix(word: &str, d: Dict, f: Freq) -> Option<String> {
        correct_with(
            word,
            d,
            f,
            crate::config::DEFAULT_SPELL_MIN_LEN,
            crate::config::DEFAULT_SPELL_MAX_RANK,
            crate::config::DEFAULT_SPELL_MAX_DIST,
        )
    }

    #[test]
    fn manual_phrase_ranking_resolves_an_automatic_abstention() {
        let d = Dict::of(&["cafe", "cake"]);
        let f = Freq::of(&[("cafe", 100), ("cake", 100)]);
        assert_eq!(correct_with("caxe", d, f, 4, 20_000, 1), None);
        assert_eq!(suggestions("caxe", d, f, None)[0], "cafe");
        let mut context = crate::complete::PhraseContext::default();
        context.observe("birthday", false);
        assert_eq!(suggestions("caxe", d, f, Some(&context))[0], "cake");
        assert!(suggestions("cake", d, f, Some(&context)).is_empty());
        assert!(suggestions("c4xe", d, f, Some(&context)).is_empty());
        assert_eq!(correct_with("caxe", d, f, 4, 20_000, 1), None);
    }

    #[test]
    fn explicit_correction_reconsiders_valid_short_and_less_common_words() {
        let d = dict(&["form", "from", "the", "work", "hello"]);
        let f = freq(&[
            ("form", 900),
            ("from", 10),
            ("the", 0),
            ("work", 100),
            ("hello", 30_000),
        ]);
        for (typed, expected) in [
            ("form", "from"),
            ("hte", "the"),
            ("wrk", "work"),
            ("hellx", "hello"),
        ] {
            let offers = correction_suggestions(typed, d, f, None);
            assert!(
                offers.iter().any(|word| word == expected),
                "{typed}: {offers:?}"
            );
            assert!(!offers.iter().any(|word| word == typed));
            assert!(!offers.is_empty());
            assert_eq!(offers, correction_suggestions(typed, d, f, None));
            if typed == "hte" {
                assert_eq!(fix(typed, d, f).as_deref(), Some("the"));
            } else {
                assert_eq!(fix(typed, d, f), None, "automatic protections for {typed}");
            }
        }
        assert!(suggestions("form", d, f, None).is_empty());
        assert!(suggestions("hte", d, f, None).is_empty());
    }

    #[test]
    fn explicit_correction_keeps_phrase_ranking_and_rejects_malformed_tokens() {
        let d = dict(&["cafe", "cake"]);
        let f = freq(&[("cafe", 100), ("cake", 100)]);
        let mut context = crate::complete::PhraseContext::default();
        context.observe("birthday", false);
        assert_eq!(correction_suggestions("caxe", d, f, None)[0], "cafe");
        assert_eq!(
            correction_suggestions("caxe", d, f, Some(&context))[0],
            "cake"
        );
        for word in [
            "c4xe",
            "cax_e",
            "https://cake",
            "ca'xe",
            "cake''s",
            "שלום",
            "c",
        ] {
            assert!(
                correction_suggestions(word, d, f, None).is_empty(),
                "{word}"
            );
        }
    }

    #[test]
    fn spelling_preserves_supported_apostrophe_suffixes_and_protected_stems() {
        let d = dict(&["receive", "class", "the", "do", "does", "doesnt"]);
        let f = freq(&[
            ("receive", 100),
            ("class", 100),
            ("the", 0),
            ("doesnt", 100),
        ]);
        assert_eq!(fix("recieve's", d, f).as_deref(), Some("receive's"));
        assert_eq!(
            correction_suggestions("recieve's", d, f, None),
            ["receive's"]
        );
        for word in [
            "receive's",
            "clas's",
            "hte's",
            "recieve'll",
            "recieve''s",
            "recieve_1's",
            "https://recieve's",
            "rec'ieve",
            "recieve'ss",
        ] {
            assert_eq!(fix(word, d, f), None, "{word}");
        }
    }

    #[test]
    fn completion_spelling_checks_the_rank_of_the_whole_apostrophe_form() {
        let d = crate::dictionary::en_dict();
        let f = crate::dictionary::en_freq();
        let mut config = Config {
            spell_max_rank: 6_000,
            ..Config::default()
        };
        let conservative = suggestions_with("recieve's", d, f, None, &config);
        assert!(!conservative.iter().any(|word| word == "receive's"));
        let rejected = assess_with("recieve's", d, f, 4, config.spell_max_rank, 1);
        assert_eq!(rejected.correction, None);
        assert!(rejected.details.contains("complete apostrophe form failed"));
        config.spell_max_rank = 15_000;
        let permissive = suggestions_with("recieve's", d, f, None, &config);
        assert!(permissive.iter().any(|word| word == "receive's"));
    }

    #[test]
    fn completion_checks_apostrophe_forms_before_limiting_offers() {
        let d = dict(&["karap", "kafap", "kagap", "kayap", "kazap"]);
        let f = freq(&[
            ("karap", 1),
            ("kafap", 2),
            ("kagap", 3),
            ("kayap", 4),
            ("kazap", 300),
            ("karaps", 10_000),
            ("kafaps", 10_001),
            ("kagaps", 10_002),
            ("kayaps", 10_003),
        ]);
        let config = Config {
            spell_max_rank: 1_000,
            spell_max_dist: 1,
            ..Config::default()
        };
        let stems = suggestions_with("katap", d, f, None, &config);
        assert_eq!(stems.len(), crate::complete::MAX_CANDIDATES);
        assert!(!stems.iter().any(|stem| stem == "kazap"));
        assert_eq!(
            suggestions_with("katap's", d, f, None, &config),
            ["kazap's"]
        );
    }

    #[test]
    fn ranked_contraction_stem_can_repair_an_existing_apostrophe_form() {
        let d = dict(&["could", "might", "should", "will", "would"]);
        let f = freq(&[("could", 200), ("should", 100), ("would", 300)]);
        let typed = "shuold've";
        assert_eq!(
            correct_with(typed, d, f, 4, 100, 1).as_deref(),
            Some("should've")
        );
        assert!(correction_suggestions(typed, d, f, None)
            .iter()
            .any(|word| word == "should've"));
        for (minimum, rank, edits) in [(7, 100, 1), (4, 99, 1), (4, 100, 0)] {
            assert_eq!(correct_with(typed, d, f, minimum, rank, edits), None);
        }
        assert_eq!(fix("shuold'll", d, f), None);
        assert_eq!(fix("should've", d, f), None);
    }

    #[test]
    fn visible_source_controls_keep_context_including_apostrophe_repairs() {
        let d = dict(&["catee"]);
        let f = freq(&[("catee", 100)]);
        let mut context = crate::complete::PhraseContext::default();
        for _ in 0..2 {
            context.retain("zzsource");
            context.retain("held");
        }
        context.retain("zzsource");
        let keep_score = |assessment: &Assessment| {
            assessment
                .details
                .split("Keep original: score ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<f32>()
                .unwrap()
        };
        for word in ["caxee", "caxee's"] {
            let literal =
                assess_with_visible_context(word, "held", d, f, 4, 20_000, 1, Some(&context));
            let unrelated =
                assess_with_visible_context(word, "unrelated", d, f, 4, 20_000, 1, Some(&context));
            let literal_best = literal.best.as_ref().expect("eligible spelling candidate");
            let unrelated_best = unrelated.best.as_ref().unwrap();
            assert_eq!(literal_best.text, unrelated_best.text);
            assert_eq!(literal_best.score, unrelated_best.score);
            assert!(
                (keep_score(&unrelated) - keep_score(&literal) - 8.0).abs() < 0.01,
                "{word}: {}\n{}",
                literal.details,
                unrelated.details,
            );
        }
    }

    #[test]
    fn automatic_phrase_context_respects_bounded_evidence_and_original() {
        let d = dict(&["cafe", "cake", "cane"]);
        let f = freq(&[("cafe", 100), ("cake", 100), ("cane", 100)]);
        let mut context = crate::complete::PhraseContext::default();
        context.observe("birthday", false);
        let assess = |d: Dict, f: Freq, context: Option<&crate::complete::PhraseContext>| {
            assess_with_context("caxe", d, f, 4, 20_000, 1, context)
        };
        assert_eq!(assess(d, f, None).correction, None);
        let resolved = assess(d, f, Some(&context));
        assert_eq!(resolved.correction.as_deref(), Some("cake"));
        assert!(resolved.details.contains("Phrase context reconsidered"));
        assert!(resolved.details.contains("score discount: 8.00"));
        context.clear();
        assert_eq!(assess(d, f, Some(&context)).correction, None);

        // Bounded context cannot overcome a large likelihood difference or
        // remove the independent keep-original and candidate-margin checks.
        context.observe("birthday", false);
        let f = freq(&[("cafe", 100), ("cake", 200), ("cane", 100)]);
        assert_eq!(assess(d, f, Some(&context)).correction, None);
        let f = freq(&[("cafe", 100), ("cake", 110), ("cane", 100)]);
        assert_eq!(
            assess(d, f, Some(&context)).correction.as_deref(),
            Some("cake")
        );
        let f = freq(&[("cafe", 100), ("cake", 110)]);
        let d = dict(&["cafe", "cake"]);
        assert_eq!(
            assess(d, f, Some(&context)).correction.as_deref(),
            Some("cake")
        );
        let f = freq(&[("cafe", 100), ("cake", 1_000)]);
        let guarded = assess(d, f, Some(&context));
        assert_eq!(
            guarded.correction, None,
            "keeping the unknown token still competes"
        );
        assert_eq!(
            guarded.best.unwrap().text,
            "cafe",
            "context cannot rescue a distant candidate"
        );
    }

    #[test]
    fn sentence_context_can_overturn_a_previously_confident_wrong_guess() {
        let d = dict(&["canee", "catee"]);
        let f = freq(&[("canee", 200), ("catee", 100)]);
        let without = assess_with_context("caxee", d, f, 4, 20_000, 1, None);
        assert_eq!(without.correction.as_deref(), Some("catee"));
        let model = "at\t100\t10000\nat the\t100\t100\nat the canee\t12\t100\ncanee\t200\t10000\ncatee\t100\t10000\nthe\t100\t10000\nthe canee\t12\t100\nthe catee\t12\t100\n";
        let mut context = crate::complete::PhraseContext::with_model(model);
        context.observe("at", false);
        context.observe("the", false);
        let with = assess_with_context("caxee", d, f, 4, 20_000, 1, Some(&context));
        assert_eq!(
            with.correction.as_deref(),
            Some("canee"),
            "{}",
            with.details
        );
        context.clear();
        assert_eq!(
            assess_with_context("caxee", d, f, 4, 20_000, 1, Some(&context)).correction,
            without.correction,
        );
    }

    #[test]
    fn joint_confidence_keeps_runners_up_beyond_the_acceptance_margin() {
        let d = dict(&["canee", "catee"]);
        let f = freq(&[("canee", 100), ("catee", 300)]);
        // The winner is visited first. A later competitor beyond the local
        // four-point acceptance margin must still limit joint confidence.
        let assessment = assess_with_context("caxee", d, f, 4, 20_000, 1, None);
        assert_eq!(assessment.correction.as_deref(), Some("canee"));
        assert!(
            assessment.lead > 4.0 && assessment.lead < 12.0,
            "{}",
            assessment.details
        );
    }

    #[test]
    fn automatic_context_keeps_spelling_protections_and_limits() {
        let d = dict(&["cafe", "cake"]);
        let f = freq(&[("cafe", 100), ("cake", 100)]);
        let mut context = crate::complete::PhraseContext::default();
        context.observe("birthday", false);
        for (word, min_len, max_rank, max_dist) in [
            ("cake", 4, 20_000, 1),
            ("ca4e", 4, 20_000, 1),
            ("caxe", 4, 20_000, 0),
            ("caxe", 5, 20_000, 1),
            ("caxe", 4, 99, 1),
            ("caxx", 4, 20_000, 1),
        ] {
            assert_eq!(
                assess_with_context(word, d, f, min_len, max_rank, max_dist, Some(&context))
                    .correction,
                None,
                "{word}"
            );
        }
        let f = freq(&[("caxe", 50), ("cafe", 100), ("cake", 100)]);
        assert_eq!(
            assess_with_context("caxe", d, f, 4, 20_000, 1, Some(&context)).correction,
            None
        );

        // Two equally supported alternatives must still abstain.
        for _ in 0..2 {
            context.retain("birthday");
            context.retain("cafe");
        }
        context.retain("birthday");
        let f = freq(&[("cafe", 100), ("cake", 100)]);
        assert_eq!(
            assess_with_context("caxe", d, f, 4, 20_000, 1, Some(&context)).correction,
            None
        );
    }

    #[test]
    fn spelling_evidence_explains_ambiguity_protection_and_limits() {
        let d = Dict::of(&["cafe", "cake"]);
        let f = Freq::of(&[("cafe", 100), ("cake", 100)]);
        let ambiguous = assess_with("caxe", d, f, 4, 20_000, 1);
        assert!(ambiguous.correction.is_none());
        assert!(ambiguous.details.contains("cafe: score"));
        assert!(ambiguous.details.contains("cake: score"));
        assert!(ambiguous.details.contains("candidates are too close"));
        assert!(ambiguous.details.contains("required minimum: 4.00"));
        assert!(assess_with("cake", d, f, 4, 20_000, 1)
            .details
            .contains("Protected dictionary word"));
        assert!(assess_with("cat", d, f, 4, 20_000, 1)
            .details
            .contains("shorter than"));
        assert!(assess_with("caxe", d, f, 4, 20_000, 0)
            .details
            .contains("disabled"));
        assert!(assess_with("ca4e", d, f, 4, 20_000, 1)
            .details
            .contains("internal punctuation"));
        assert!(assess_with("zzzz", d, f, 4, 20_000, 1)
            .details
            .contains("No candidate passed"));
    }

    #[test]
    fn adaptive_typo_classes_require_repetition_and_have_a_small_cap() {
        assert_eq!(typo_class("watre", "water"), Some(0));
        assert_eq!(typo_class("gello", "hello"), Some(1));
        assert_eq!(typo_class("helo", "hello"), Some(2));
        for (typed, fixed) in [("hello", "hello"), ("xxllo", "hello"), ("שלום", "hello")] {
            assert_eq!(typo_class(typed, fixed), None);
        }
        assert_eq!(typo_discount("watre", "water", [1, 0, 0]), 0.0);
        assert_eq!(typo_discount("watre", "water", [2, 0, 0]), 4.0);
        assert_eq!(
            typo_discount("watre", "water", [u64::MAX, 0, 0]),
            MAX_TYPO_DISCOUNT
        );
        assert_eq!(typo_discount("gello", "hello", [100, 0, 0]), 0.0);
    }

    #[test]
    fn missing_and_extra_openings_keep_the_existing_confidence_gates() {
        let d = dict(&["computer", "keyboard", "hello"]);
        let f = freq(&[("computer", 100), ("keyboard", 500), ("hello", 50)]);
        for (typed, expected) in [
            ("omputer", "computer"),
            ("xcomputer", "computer"),
            ("eyboard", "keyboard"),
            ("xkeyboard", "keyboard"),
        ] {
            assert_eq!(fix(typed, d, f).as_deref(), Some(expected));
            assert_eq!(correct_with(typed, d, f, 4, 20_000, 1), None);
        }
        assert_eq!(fix("ello", d, f), None);
        assert_eq!(fix("xhello", d, f), None);
        assert_eq!(
            fix(
                "omputer",
                dict(&["omputer", "computer"]),
                freq(&[("omputer", 500), ("computer", 100)])
            ),
            None
        );
    }

    #[test]
    fn edited_openings_allow_later_typos_within_the_existing_budget() {
        let d = dict(&["communication"]);
        let f = freq(&[("communication", 100)]);
        for typed in ["ommunicaton", "xcommuncation", "vommuncation"] {
            assert_eq!(
                fix(typed, d, f).as_deref(),
                Some("communication"),
                "{typed}"
            );
            assert_eq!(correct_with(typed, d, f, 4, 20_000, 1), None);
            assert_eq!(fix(typed, d, freq(&[("communication", 20_001)])), None);
        }
        assert_eq!(fix("pommuncation", d, f).as_deref(), Some("communication"));
        assert_eq!(
            fix(
                "ommunicaton",
                dict(&["ommunicaton", "communication"]),
                freq(&[("ommunicaton", 50), ("communication", 100)])
            ),
            None
        );
    }

    #[test]
    fn long_typos_can_use_three_edits_but_conservative_cannot() {
        let d = dict(&["wonderful"]);
        let f = freq(&[("wonderful", 100)]);
        assert_eq!(fix("wonqerqxl", d, f).as_deref(), Some("wonderful"));
        assert_eq!(correct_with("wonqerqxl", d, f, 4, 20_000, 2), None);
        assert_eq!(correct_with("wonqerqxl", d, f, 4, 20_000, 1), None);
    }

    #[test]
    fn broader_spelling_recovers_less_common_long_words_with_multiple_slips() {
        for (typed, intended, rank) in [
            ("baloonsz", "balloons", 65_000),
            ("keybozrp", "keyboard", 12_000),
        ] {
            let d = dict(&[intended]);
            let f = freq(&[(intended, rank)]);
            let result = assess_with(
                typed,
                d,
                f,
                crate::config::DEFAULT_SPELL_MIN_LEN,
                crate::config::DEFAULT_SPELL_MAX_RANK,
                crate::config::DEFAULT_SPELL_MAX_DIST,
            );
            assert_eq!(
                result.correction.as_deref(),
                Some(intended),
                "{}",
                result.details
            );
            assert_eq!(correct_with(typed, d, f, 4, 75_000, 1), None);
            assert_eq!(correct_with(typed, d, f, 4, 1_000, 3), None);
            assert_eq!(correct_with(typed, d, f, typed.len() + 1, 75_000, 3), None);
        }
    }

    #[test]
    fn aggressive_reach_keeps_short_names_and_configured_limits() {
        for (typed, intended) in [
            ("helooo", "hello"),
            ("comqztxr", "computer"),
            ("pomputer", "computer"),
        ] {
            let d = dict(&[intended]);
            let f = freq(&[(intended, 100)]);
            assert_eq!(fix(typed, d, f).as_deref(), Some(intended), "{typed}");
            assert_eq!(correct_with(typed, d, f, 4, 50_000, 1), None);
        }
        let d = dict(&["keyboard"]);
        let f = freq(&[("keyboard", 40_000)]);
        assert_eq!(fix("keyboarx", d, f).as_deref(), Some("keyboard"));
        assert_eq!(correct_with("keyboarx", d, f, 4, 20_000, 3), None);
        assert_eq!(
            fix("supino", dict(&["suing"]), freq(&[("suing", 9_986)])),
            None
        );
    }

    #[test]
    fn unranked_dictionary_words_compete_with_common_near_matches() {
        let d = dict(&["stagy", "stay", "kilp", "kill", "tabel", "table"]);
        let f = freq(&[("stay", 219), ("kill", 243), ("table", 816)]);
        for (word, candidate) in [("stagy", "stay"), ("kilp", "kill"), ("tabel", "table")] {
            let result = assess_with(word, d, f, 4, 50_000, 3);
            assert_eq!(result.correction, None, "{word}: {}", result.details);
            assert_eq!(result.best.unwrap().text, candidate);
            assert!(result.details.contains("unranked dictionary word"));
            assert!(correction_suggestions(word, d, f, None)
                .iter()
                .any(|s| s == candidate));
        }
    }

    #[test]
    fn rare_dictionary_entries_need_strong_frequency_and_edit_evidence() {
        let d = dict(&["thos", "this", "helo", "hello", "form", "from"]);
        let f = freq(&[("this", 16), ("hello", 500), ("from", 20), ("form", 40_000)]);
        assert_eq!(fix("thos", d, f).as_deref(), Some("this"));
        assert_eq!(fix("helo", d, f).as_deref(), Some("hello"));
        assert_eq!(fix("form", d, f), None, "attested rare words stay intact");
        assert_eq!(fix("helo", d, freq(&[("hello", 1_001)])), None);
        assert_eq!(correct_with("thos", d, f, 4, 10, 2), None);
        assert_eq!(correct_with("thos", d, f, 5, 20_000, 2), None);
        assert_eq!(correct_with("thos", d, f, 4, 20_000, 0), None);
    }

    #[test]
    fn length_pruning_keeps_discounted_insertions_and_deletions() {
        for (typed, intended) in [
            ("baloons", "balloons"),
            ("commmittee", "committee"),
            ("comittee", "committee"),
            ("comitte", "committee"),
            ("committteee", "committee"),
        ] {
            let d = dict(&[intended]);
            let f = freq(&[(intended, 100)]);
            assert_eq!(fix(typed, d, f).as_deref(), Some(intended), "{typed}");
        }
        // Three discounted deletions fit a long word's budget; three full
        // edits (the former length filter) did not fit the configured limit.
        let d = dict(&["committee"]);
        let f = freq(&[("committee", 100)]);
        assert_eq!(
            correct_with("commmittteee", d, f, 4, 20_000, 2).as_deref(),
            Some("committee")
        );
    }

    #[test]
    fn corrects_a_one_letter_typo() {
        let d = dict(&["hello", "hell"]);
        let f = freq(&[("hello", 500), ("hell", 4000)]);
        // "helo" is one insertion away from "hello" and one substitution away
        // from "hell"; restoring the dropped half of the "ll" is the cheaper
        // edit, and the more common word too.
        assert_eq!(fix("helo", d, f).as_deref(), Some("hello"));
    }

    #[test]
    fn close_distinct_candidates_are_not_silently_chosen() {
        let d = dict(&["baker", "barer"]);
        for entries in [
            [("baker", 100), ("barer", 101)],
            [("baker", 101), ("barer", 100)],
        ] {
            assert_eq!(fix("baxer", d, freq(&entries)), None);
        }
        assert_eq!(
            fix("baxer", d, freq(&[("baker", 100), ("barer", 10_000)])).as_deref(),
            Some("baker")
        );
        // A corpus token outside the dictionary must not become a runner-up.
        assert_eq!(
            fix(
                "baxer",
                dict(&["baker"]),
                freq(&[("baker", 100), ("barer", 101)])
            )
            .as_deref(),
            Some("baker")
        );
    }

    #[test]
    fn a_slip_beats_a_more_common_misspelling() {
        let d = dict(&["hello", "help"]);
        // "help" is the more common word, but restoring the dropped half of the
        // "ll" is likelier enough to outweigh the small frequency gap.
        let f = freq(&[("help", 140), ("hello", 203)]);
        assert_eq!(fix("helo", d, f).as_deref(), Some("hello"));
        // Same the other way round: an extra letter in a double.
        assert_eq!(fix("hellp", d, f).as_deref(), Some("help"));
    }

    #[test]
    fn a_far_more_common_word_outweighs_a_slightly_likelier_slip() {
        // The noisy channel's whole point: the prior is a factor, not a
        // tie-break. "hellp" is a cheaper edit from "hello" (un-doubling an "l")
        // than from "help" (an adjacent-key insertion), but when "help" is four
        // orders of magnitude more common, "help" is what the user meant.
        // "helo" is a cheaper edit from "hello" (restoring a double) than from
        // "help" (an adjacent-key substitution) …
        let d = dict(&["hello", "help"]);
        let f = freq(&[("help", 5), ("hello", 40_000)]);
        // … but four orders of magnitude of frequency outweigh that.
        assert_eq!(fix("helo", d, f).as_deref(), Some("help"));
        // Ranked close together, the likelier slip wins again.
        let f_close = freq(&[("help", 5), ("hello", 12)]);
        assert_eq!(fix("helo", d, f_close).as_deref(), Some("hello"));
    }

    #[test]
    fn a_neighbouring_key_beats_a_distant_one() {
        // "s" and "d" are neighbours; "s" and "t" are not. Both candidates are
        // one substitution away and the distant one is the more common word.
        let d = dict(&["wands", "wants"]);
        let f = freq(&[("wants", 100), ("wands", 900)]);
        assert_eq!(fix("wanss", d, f).as_deref(), Some("wands"));
    }

    #[test]
    fn a_token_the_corpus_knows_is_never_corrected() {
        // "sami" isn't a dictionary word, but it is a name people type; the
        // frequency list ranking it inside max_rank is what saves it from
        // becoming "same".
        let d = dict(&["same"]);
        let f = freq(&[("same", 240), ("sami", 18_299)]);
        assert_eq!(fix("sami", d, f), None);
        // An unseen short name now competes through the keep-original action.
        let f_unseen = freq(&[("same", 240)]);
        assert_eq!(fix("sami", d, f_unseen), None);
    }

    #[test]
    fn a_misspelling_in_the_corpus_tail_is_still_corrected() {
        // Corpora are transcripts of real writing, so common misspellings do
        // appear in them — far down the list. Being seen is only protection
        // when it is seen *often*.
        let d = dict(&["address"]);
        let f = freq(&[("address", 1_141), ("adress", 42_567)]);
        assert_eq!(fix("adress", d, f).as_deref(), Some("address"));
    }

    #[test]
    fn unranked_compound_swaps_require_both_components_and_a_distant_rival() {
        let d = dict(&["front", "end", "frontend", "friend"]);
        let f = freq(&[("front", 500), ("end", 350), ("friend", 250)]);
        assert_eq!(fix("frotnend", d, f).as_deref(), Some("frontend"));
        for missing in [
            dict(&["front", "frontend", "friend"]),
            dict(&["front", "end", "friend"]),
        ] {
            assert_ne!(fix("frotnend", missing, f).as_deref(), Some("frontend"));
        }
        assert_eq!(
            fix("frotnend", dict(&["front", "end", "frontend"]), f),
            None
        );
    }

    #[test]
    fn ranked_swaps_challenge_costly_edits_without_bypassing_user_limits() {
        let d = dict(&["compile", "complete", "relate", "relates"]);
        let f = freq(&[
            ("compile", 31_000),
            ("complete", 1_300),
            ("relate", 8_000),
            ("relates", 22_000),
        ]);
        assert_eq!(fix("complie", d, f).as_deref(), Some("compile"));
        assert_eq!(fix("relatse", d, f).as_deref(), Some("relates"));
        assert_eq!(
            correct_with("relatse", d, f, 4, 21_999, 1).as_deref(),
            Some("relate")
        );
        assert_eq!(
            fix("relatse", dict(&["relate"]), f).as_deref(),
            Some("relate")
        );
        assert_eq!(fix("complie", dict(&["compile"]), f), None);
        assert_eq!(correct_with("complie", d, f, 4, 75_000, 0), None);
    }

    #[test]
    fn corrects_a_transposition() {
        let d = dict(&["their", "there"]);
        let f = freq(&[("their", 100)]);
        assert_eq!(fix("theri", d, f).as_deref(), Some("their"));
    }

    #[test]
    fn leaves_a_real_word_alone() {
        let d = dict(&["form", "from"]);
        let f = freq(&[("from", 10), ("form", 900)]);
        // "form" is a word, even though "from" is far more common: never
        // second-guess something the dictionary already knows.
        assert_eq!(fix("form", d, f), None);
    }

    #[test]
    fn leaves_an_unknown_word_with_no_near_match_alone() {
        let d = dict(&["hello"]);
        let f = freq(&[("hello", 500)]);
        assert_eq!(fix("zqxjk", d, f), None);
    }

    #[test]
    fn short_words_keep_their_first_letter() {
        // "sork" is one substitution from both "work" and "sort". Only the one
        // that keeps the first letter is even scanned for, and that is
        // deliberate: rewriting the opening of a word is what turns a name into
        // an unrelated word.
        let d = dict(&["work", "sort"]);
        let f = freq(&[("work", 100), ("sort", 900)]);
        let assessment = assess_with("sork", d, f, 4, 20_000, 3);
        assert_eq!(assessment.best.unwrap().text, "sort");
        assert_eq!(
            assessment.correction, None,
            "a sole candidate need not beat keeping a short unknown token"
        );
    }

    #[test]
    fn first_two_letter_transposition_is_allowed() {
        let d = dict(&["the"]);
        let f = freq(&[("the", 0)]);
        // Below the default minimum length, so it needs an explicit min_len.
        assert_eq!(
            correct_with("hte", d, f, 3, 20_000, 1).as_deref(),
            Some("the")
        );
    }

    #[test]
    fn short_words_are_left_alone_by_default() {
        // Initialisms and names ("ori", "sam") must survive untouched; the
        // default minimum length is what protects them.
        let d = dict(&["or", "orb"]);
        let f = freq(&[("or", 50), ("orb", 900)]);
        assert_eq!(fix("ori", d, f), None);
    }

    #[test]
    fn rare_words_are_not_suggested() {
        // "helo" is one edit from "helot", but nobody meant to type "helot".
        let d = dict(&["helot"]);
        let f = freq(&[("helot", 45_000)]);
        assert_eq!(fix("helo", d, f), None);
    }

    #[test]
    fn candidate_must_be_in_the_dictionary_too() {
        // Present in the frequency list (which is corpus-derived and contains
        // junk) but not a dictionary word → not a suggestion.
        let d = dict(&["hello"]);
        let f = freq(&[("helo", 300), ("hella", 800)]);
        assert_eq!(fix("hellu", d, f), None);
    }

    #[test]
    fn words_with_digits_are_never_corrected() {
        let d = dict(&["test"]);
        let f = freq(&[("test", 100)]);
        assert_eq!(fix("test1", d, f), None);
    }

    #[test]
    fn a_short_word_never_gets_a_two_edit_correction() {
        // Six-letter words only receive the cheap-edit budget. Rewriting this
        // name requires more cost than that budget permits.
        let d = dict(&["cloud"]);
        let f = freq(&[("cloud", 900)]);
        assert_eq!(fix("claude", d, f), None);
        assert_eq!(correct_with("claude", d, f, 4, 20_000, 3), None);
    }

    #[test]
    fn a_long_word_gets_a_two_edit_correction() {
        let d = dict(&["keyboard"]);
        let f = freq(&[("keyboard", 3_000)]);
        // Two edits (missing "y", swapped "ao") on an eight-letter word.
        assert_eq!(fix("keboadr", d, f).as_deref(), Some("keyboard"));
        // Past one edit the rank budget is halved, so 3000 passes under
        // 20000/2 = 10000 …
        assert_eq!(
            correct_with("keboadr", d, f, 4, 20_000, 2).as_deref(),
            Some("keyboard")
        );
        // … but the same word would not clear a tighter budget.
        assert_eq!(correct_with("keboadr", d, f, 4, 4_000, 2), None);
        // And capping the distance at one edit rules it out entirely.
        assert_eq!(correct_with("keboadr", d, f, 4, 20_000, 1), None);
    }

    #[test]
    fn a_badly_mangled_long_word_is_still_recovered() {
        // Two slips in one word — a dropped "a" and a doubled "l" — which a
        // one-edit speller has to give up on and a nine-letter word can afford.
        let d = dict(&["beautiful"]);
        let f = freq(&[("beautiful", 800)]);
        assert_eq!(fix("beutifull", d, f).as_deref(), Some("beautiful"));
        assert_eq!(correct_with("beutifull", d, f, 4, 20_000, 1), None);
        // Past one edit the candidate has to be twice as common: 800 clears
        // 20000/2, but not 1000/2 = 500.
        assert_eq!(correct_with("beutifull", d, f, 4, 1_000, 3), None);
    }

    #[test]
    fn one_edit_wins_over_two() {
        let d = dict(&["batter", "better"]);
        // "bettes" is one edit from "better" and two from "batter"; the
        // rarer-but-closer word wins.
        let f = freq(&[("batter", 100), ("better", 5_000)]);
        assert_eq!(
            correct_with("bettes", d, f, 4, 20_000, 2).as_deref(),
            Some("better")
        );
    }

    #[test]
    fn distance_zero_disables_correction() {
        let d = dict(&["hello"]);
        let f = freq(&[("hello", 500)]);
        assert_eq!(correct_with("helo", d, f, 4, 20_000, 0), None);
    }

    #[test]
    fn prefix_search_admits_complete_alignments_at_their_known_cost() {
        let mut dp = Dp::default();
        let mut pairs = vec![
            ("xxcomputer".into(), "computer".into()),
            ("xocmputer".into(), "computer".into()),
            ("xmoputer".into(), "computer".into()),
            ("omputer".into(), "computer".into()),
            ("computerx".into(), "computer".into()),
            ("comittee".into(), "committee".into()),
            ("tounge".into(), "tongue".into()),
            ("ropblem".into(), "problem".into()),
        ];
        pairs.extend(RULES.iter().map(|rule| {
            (
                format!("{}testing", rule.from),
                format!("{}testing", rule.to),
            )
        }));
        for (typed, intended) in pairs {
            let cost = dp
                .distance(typed.as_bytes(), intended.as_bytes(), 1_000)
                .unwrap();
            for end in 1..=intended.len() {
                assert!(
                    dp.align(typed.as_bytes(), &intended.as_bytes()[..end], cost, true)
                        .is_some(),
                    "{typed} -> {intended}: prefix {} rejected at complete cost {cost}",
                    &intended[..end]
                );
            }
        }
    }

    #[test]
    fn a_single_stray_final_key_does_not_discount_multiple_deletions() {
        let mut dp = Dp::default();
        assert_eq!(
            dp.distance(b"computerx", b"computer", COST_STRAY_KEY),
            Some(COST_STRAY_KEY)
        );
        assert_eq!(
            dp.distance(b"somewh", b"somew", 1_000),
            Some(COST_HOMOPHONE)
        );
        assert_eq!(dp.distance(b"yarden", b"yard", CHEAPLY_EXPLAINED), None);
        assert_eq!(dp.distance(b"toml", b"tom", COST_VOWEL), None);
        assert_eq!(fix("yarden", dict(&["yard"]), freq(&[("yard", 500)])), None);
    }

    #[test]
    fn a_spelling_rule_costs_one_edit_not_several() {
        // The Brill–Moore payoff: "ant" → "ent" is one decision the writer made,
        // so "dependant" is a single (cheap) edit from "dependent" rather than
        // the two or three a single-character model would charge.
        let mut dp = Dp::default();
        let cost =
            |dp: &mut Dp, a: &str, b: &str| dp.distance(a.as_bytes(), b.as_bytes(), 10 * COST_EDIT);
        assert_eq!(cost(&mut dp, "dependant", "dependent"), Some(COST_SPELLING));
        assert_eq!(cost(&mut dp, "existance", "existence"), Some(COST_SPELLING));
        // Word-initial rules carry no position penalty — that is the whole
        // reason a phonetic spelling is reachable at all.
        assert_eq!(cost(&mut dp, "fone", "phone"), Some(COST_HOMOPHONE));
        assert_eq!(cost(&mut dp, "nife", "knife"), Some(COST_HOMOPHONE));
        // And a rule beats spelling the same change out letter by letter.
        assert!(cost(&mut dp, "fisical", "physical").unwrap() < 2 * COST_EDIT);
    }

    #[test]
    fn a_first_letter_edit_is_expensive_but_not_forbidden() {
        let mut dp = Dp::default();
        // Substituting the first letter costs the edit plus the surcharge …
        assert_eq!(
            dp.distance(b"sort", b"tort", 10 * COST_EDIT),
            Some(COST_EDIT + COST_INITIAL)
        );
        // … while the same substitution in the middle is just the edit.
        assert_eq!(
            dp.distance(b"tosrt", b"tobrt", 10 * COST_EDIT),
            Some(COST_EDIT)
        );
        // A transposed opening is exempt: every letter survives, reordered.
        assert_eq!(
            dp.distance(b"hte", b"the", 10 * COST_EDIT),
            Some(COST_TRANSPOSE)
        );
    }

    #[test]
    fn edit_costs_rank_the_likely_slips_below_a_plain_edit() {
        let mut dp = Dp::default();
        let mut cost = |a: &str, b: &str| dp.distance(a.as_bytes(), b.as_bytes(), 10 * COST_EDIT);
        assert_eq!(
            cost("helo", "hello"),
            Some(COST_DOUBLE),
            "restores a double"
        );
        assert_eq!(cost("hellp", "help"), Some(COST_DOUBLE), "un-doubles");
        assert_eq!(cost("hleo", "helo"), Some(COST_TRANSPOSE), "transposition");
        assert_eq!(
            cost("wans", "wand"),
            Some(COST_ADJACENT_ROW),
            "the key beside it in the same row"
        );
        assert_eq!(
            cost("wang", "want"),
            Some(COST_ADJACENT_DIAG),
            "a key one row over"
        );
        // An extra letter next to the key beside it: two keys caught at once,
        // not a letter the writer believed in.
        assert_eq!(cost("worjk", "work"), Some(COST_STRAY_KEY), "stray key");
        assert_eq!(
            cost("worqk", "work"),
            Some(COST_EDIT),
            "an extra letter from nowhere near is still a full edit"
        );
        assert_eq!(cost("mork", "mort"), Some(COST_EDIT), "unrelated letter");
        assert_eq!(cost("hello", "hello"), Some(0), "no edit");
    }

    #[test]
    fn the_prior_is_a_factor_not_a_tie_break() {
        // Ten times more common is worth about a third of a plain edit …
        let decade = score(0, 990, "") - score(0, 90, "");
        assert!(
            (15.0..25.0).contains(&decade),
            "a decade of rank is worth {decade} cost units"
        );
        // … so it can overturn a small channel difference but never a whole
        // extra edit.
        assert!(score(COST_DOUBLE, 40_000, "") > score(COST_ADJACENT_ROW, 5, ""));
        // And a whole extra plain edit is never bought by frequency: the
        // cheapest candidate at the very bottom of the 50k list still beats a
        // one-edit-dearer candidate at the very top.
        assert!(score(COST_EDIT, 0, "") > score(0, 50_000, ""));
    }

    #[test]
    fn early_rank_ceiling_keeps_every_admissible_cost() {
        for max_rank in [0, 1, 1_000, 20_000, 75_000, 250_000, u32::MAX] {
            for len in [3, LONG_ENOUGH_FOR_TWO - 1, LONG_ENOUGH_FOR_TWO, MAX_LEN] {
                for cost in 0..=3 * COST_EDIT {
                    let last_allowed = rank_budget(cost, max_rank, len);
                    assert!(cost_limit_for_rank(last_allowed, max_rank, len) >= cost);
                }
            }
        }
    }

    #[test]
    fn bounded_alignment_matches_full_matrix_across_budgets_and_reused_storage() {
        for rule in RULES {
            assert!(rule.cost >= rule.from.len().abs_diff(rule.to.len()) as u32 * COST_DOUBLE);
        }
        let mut dp = Dp::default();
        let mut check = |typed: &[u8], intended: &[u8]| {
            // This budget admits every cell, even at opposite corners.
            let full = dp.distance(typed, intended, u32::MAX).unwrap();
            let lower = Subsequence::new(std::str::from_utf8(typed).unwrap()).bound(intended);
            assert!(
                lower <= full,
                "{typed:?} / {intended:?} at {lower} > {full}"
            );
            for budget in [0, 55, 100, 150, 200, 300, full.saturating_sub(1), full] {
                assert_eq!(
                    dp.distance(typed, intended, budget),
                    (full <= budget).then_some(full),
                    "{typed:?} / {intended:?} at {budget}",
                );
            }
        };
        for rule in RULES {
            for (left, right) in [("", "word"), ("typed", "end"), ("final", "")] {
                let typed = format!("{left}{}{right}", rule.from);
                let intended = format!("{left}{}{right}", rule.to);
                check(typed.as_bytes(), intended.as_bytes());
                check(intended.as_bytes(), typed.as_bytes());
            }
        }
        for word in [
            "keyboad",
            "phph",
            "xx",
            "recieve",
            "computerx",
            "compuuter",
            "abacaba",
        ] {
            for other in ["keyboard", "ff", "ksks", "receive", "computer", "baaacba"] {
                check(word.as_bytes(), other.as_bytes());
            }
        }
    }

    #[test]
    fn distance_bails_out_past_the_budget() {
        let mut dp = Dp::default();
        assert_eq!(dp.distance(b"hello", b"zzzzzzzz", COST_EDIT), None);
        // The bail-out must not change the answer for anything inside budget.
        assert_eq!(dp.distance(b"helo", b"hello", COST_EDIT), Some(COST_DOUBLE));
    }

    #[test]
    fn speculative_alignment_preserves_ranking_limits_and_rejection_evidence() {
        let dict = crate::dictionary::en_dict();
        let freq = crate::dictionary::en_freq();
        let cfg = Config::default();
        assert!(Prepared::scan("comqztxr".into(), &cfg, || true).is_none());
        let mut context = crate::complete::PhraseContext::default();
        for w in ["please", "check", "your"] {
            context.observe(w, false);
        }
        for word in [
            "keyboad",
            "comqztxr",
            "xomputer",
            "restaraunt",
            "misspeling",
            "xocmputer",
            "recieve",
            "zzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            let scan = std::sync::Arc::new(Prepared::scan(word.into(), &cfg, || false).unwrap());
            for (input, rank, distance) in [
                (word, cfg.spell_max_rank, 3),
                (word, 3000, 2),
                ("differnt", cfg.spell_max_rank, 3),
            ] {
                let assess = |ctx: &crate::complete::PhraseContext| {
                    assess_with_context(input, dict, freq, 4, rank, distance, Some(ctx))
                };
                context.prepared = None;
                let ordinary = assess(&context);
                context.prepared = Some(scan.clone());
                let ready = assess(&context);
                assert_eq!(ready.details, ordinary.details);
                assert_eq!(ready.correction, ordinary.correction);
                assert_eq!(ready.abstain, ordinary.abstain);
                assert_eq!(ready.lead, ordinary.lead);
            }
        }
    }

    #[test]
    fn subsequence_rejects_reordering_and_handles_the_last_bit() {
        assert_eq!(Subsequence::new("abcdef").common(b"fedcba"), 1);
        let word = "a".repeat(63) + "b";
        let bound = Subsequence::new(&word);
        assert_eq!(bound.common(word.as_bytes()), 64);
        assert_eq!(bound.common(b"baab"), 3);
        assert_eq!(bound.common(b"'b"), 1);
    }

    /// Compare the pruning bound to a full-budget alignment after up to
    /// three mutations. Include block confusions and punctuation in targets.
    fn compare_bounds(samples: usize, lengths: std::ops::Range<usize>) {
        let mut state = 12345u64;
        let mut pick = |limit: usize| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 32) as usize % limit
        };
        let mut dp = Dp::default();
        for seed in 0..samples {
            let len = lengths.start + pick(lengths.len());
            let mut word: String = (0..len)
                .map(|_| char::from(b'a' + pick(26) as u8))
                .collect();
            let rule = &RULES[pick(RULES.len())];
            let at = pick(len);
            word.insert_str(at, rule.from);
            let mut candidate = word.as_bytes().to_vec();
            candidate.splice(at..at + rule.from.len(), rule.to.bytes());
            for _ in 0..pick(3) {
                let i = pick(candidate.len());
                let letter = b"abcdefghijklmnopqrstuvwxyz'"[pick(27)];
                match pick(4) {
                    0 => candidate.insert(i, letter),
                    1 => {
                        candidate.remove(i);
                    }
                    2 => candidate[i] = letter,
                    _ => candidate[i.saturating_sub(1)..=i].reverse(),
                }
            }
            let bound = Subsequence::new(&word).bound(&candidate);
            let exact = dp.distance(word.as_bytes(), &candidate, 5000).unwrap();
            assert!(
                bound <= exact,
                "seed {seed}: {word} / {candidate:?}: {bound} > {exact}"
            );
        }
    }

    #[test]
    fn missing_intended_letters_distinguish_doubles_rules_and_distant_keys() {
        let typed = Subsequence::new("aaaaaaaa");
        assert_eq!(typed.bound(b"aaaaaaaal"), COST_EDIT);
        assert_eq!(typed.bound(b"aaaaaaaaa"), COST_DOUBLE);
        assert_eq!(typed.bound(b"aaaaaaaas"), COST_ADJACENT_ROW);
        assert_eq!(
            Subsequence::new("aaaaaaaf").bound(b"aaaaaaaph"),
            COST_DOUBLE
        );
    }

    #[test]
    fn initial_penalty_respects_swaps_rotations_and_block_edits() {
        for (word, candidate, extra) in [
            ("hte", "the", 0),
            ("bca", "abc", 0),
            ("abc", "bca", 0),
            ("fone", "phone", 0),
            ("phone", "fone", 0),
            ("word", "zord", COST_INITIAL),
        ] {
            let letters = Subsequence::new(word);
            let target = candidate.as_bytes();
            assert_eq!(
                letters.bound(target),
                letters.edit_bound(target, u32::MAX) + extra
            );
            assert!(
                letters.bound(target)
                    <= Dp::default()
                        .distance(word.as_bytes(), target, u32::MAX)
                        .unwrap()
            );
        }
    }

    #[test]
    fn initial_pruning_preserves_manual_frequency_offers_and_scores() {
        let dict = crate::dictionary::en_dict();
        let freq = crate::dictionary::en_freq();
        for word in [
            "hte",
            "form",
            "recieve",
            "fone",
            "knwo",
            "xomputer",
            "neurodivergnet",
        ] {
            let scan = |prune: bool| {
                let budget = if word.len() < DIST2_MIN_LEN { 2 } else { 3 } * COST_EDIT;
                let mut search = Search::new(word, budget, u32::MAX);
                if !prune {
                    // Treat every opening as exempt, as in the original scan.
                    search.typed_letters.openings = u32::MAX;
                }
                search.manual = true;
                search.offers = Some(Vec::new());
                freq.for_each_with_prefix("", |candidate, rank| {
                    search.consider(candidate, rank, dict)
                });
                search.offers.unwrap()
            };
            assert_eq!(scan(true), scan(false), "{word}");
        }
    }

    #[test]
    fn generated_bound_smoke() {
        compare_bounds(2048, 8..17);
        compare_bounds(2048, 1..8);
    }

    #[test]
    #[ignore = "three million full-budget spelling comparisons"]
    fn omega_alignment_stress() {
        compare_bounds(2_000_000, 8..17);
        compare_bounds(1_000_000, 1..8);
    }

    #[test]
    fn the_subsequence_bound_never_overstates_the_distance() {
        // The pre-filter is only sound if it can't reject a candidate the real
        // distance would have accepted, so check it against the matrix itself.
        let mut dp = Dp::default();
        for (a, b) in [
            ("thos", "this"),
            ("helo", "hello"),
            ("hellp", "help"),
            ("theri", "their"),
            ("beutifull", "beautiful"),
            ("keboadr", "keyboard"),
            ("adress", "address"),
            // The stray-key discount is a cheaper edit than the bound knew
            // about before it was derived from the table — check it here too.
            ("worjk", "work"),
            ("mnake", "make"),
            ("fone", "phone"),
            ("phph", "ff"),
            ("xx", "ksks"),
            ("oox", "uks"),
            ("dependant", "dependent"),
            ("hello", "hello"),
        ] {
            let real = dp
                .distance(a.as_bytes(), b.as_bytes(), 10 * COST_EDIT)
                .expect("within budget");
            let bound = Subsequence::new(a).bound(b.as_bytes());
            assert!(bound <= real, "{a} -> {b}: bound {bound} > real {real}");
        }
        // And it does reject the obviously unrelated.
        assert!(Subsequence::new("hello").bound(b"zqxjkvw") > COST_EDIT);
    }

    #[test]
    fn the_rule_table_stays_within_what_the_matrix_assumes() {
        for rule in RULES {
            assert!(!rule.from.is_empty(), "{:?} needs a typed side", rule.to);
            assert!(rule.from.len() <= MAX_RULE_LEN, "{} too long", rule.from);
            assert!(rule.to.len() <= MAX_RULE_LEN, "{} too long", rule.to);
            assert!(rule.from != rule.to, "{} is not an edit", rule.from);
            for side in [rule.from, rule.to] {
                assert!(
                    side.bytes().all(|b| b.is_ascii_lowercase()),
                    "{side} is not typeable"
                );
            }
            let bound = Subsequence::new(rule.from).bound(rule.to.as_bytes());
            assert!(bound <= rule.cost, "{} -> {}", rule.from, rule.to);
        }
        const {
            assert!(
                COST_DOUBLE <= COST_STRAY_KEY
                    && COST_DOUBLE <= COST_ADJACENT_ROW
                    && COST_DOUBLE <= COST_ADJACENT_DIAG
                    && COST_DOUBLE <= COST_VOWEL
                    && COST_DOUBLE <= COST_EDIT
            )
        }
    }

    #[test]
    fn keyboard_tables_match_reference_geometry() {
        let rows: &[&[u8]] = &[b"qwertyuiop", b"asdfghjkl;'", b"zxcvbnm,./"];
        let position = |letter| {
            rows.iter().enumerate().find_map(|(r, keys)| {
                keys.iter()
                    .position(|&key| key == letter)
                    .map(|c| (r as i32, (2 * c + r) as i32))
            })
        };
        for key in 0..=127 {
            assert_eq!(qwerty_pos(key), position(key));
        }
        for a in b'a'..=b'z' {
            let (row, col) = position(a).unwrap();
            for b in b'a'..=b'z' {
                let (r, c) = position(b).unwrap();
                let slip = if a == b || (row - r).abs() > 1 || (col - c).abs() > 2 {
                    None
                } else if row == r {
                    Some(COST_ADJACENT_ROW)
                } else {
                    Some(COST_ADJACENT_DIAG)
                };
                let cost = if a == b {
                    0
                } else if is_vowel(a) && is_vowel(b) {
                    COST_VOWEL
                } else {
                    COST_EDIT
                };
                assert_eq!(adjacent_cost(a, b), slip);
                assert_eq!(sub_cost(a, b), slip.unwrap_or(cost));
            }
        }
    }

    #[test]
    fn adjacency_follows_the_keyboard() {
        assert!(adjacent(b'g', b'f'), "same row");
        assert!(adjacent(b'g', b't'), "row above");
        assert!(adjacent(b'g', b'b'), "row below");
        assert!(!adjacent(b'g', b'p'), "across the keyboard");
        assert!(!adjacent(b'a', b'a'), "a key is not its own neighbour");
    }

    #[test]
    fn sliding_along_a_row_is_likelier_than_reaching_across_one() {
        assert_eq!(adjacent_cost(b'g', b'f'), Some(COST_ADJACENT_ROW));
        assert_eq!(adjacent_cost(b'g', b't'), Some(COST_ADJACENT_DIAG));
        assert_eq!(adjacent_cost(b'g', b'b'), Some(COST_ADJACENT_DIAG));
        assert_eq!(adjacent_cost(b'g', b'p'), None);
        const { assert!(COST_ADJACENT_ROW < COST_ADJACENT_DIAG) };
    }

    #[test]
    fn an_extra_letter_is_priced_by_what_it_could_have_come_from() {
        // Half of a double, typed twice.
        assert_eq!(extra_cost(b"hellp", 4), COST_DOUBLE);
        // A neighbour of the key beside it: two keys caught at once. Checked
        // in both directions, since the hand can catch the extra key on the
        // way in or on the way out.
        assert_eq!(
            extra_cost(b"worjk", 4),
            COST_STRAY_KEY,
            "next to the letter after"
        );
        assert_eq!(
            extra_cost(b"mnake", 2),
            COST_STRAY_KEY,
            "next to the letter before"
        );
        // A letter from the other side of the keyboard explains nothing about
        // the hand, so it stays a misspelling.
        assert_eq!(extra_cost(b"worqk", 4), COST_EDIT);
    }

    #[test]
    fn a_dropped_letter_is_not_explained_by_the_keyboard() {
        // The asymmetry: adjacency is about keys that were *hit*. "make" is
        // missing nothing because of where "n" sits, so restoring a letter
        // next to its neighbour is still a plain edit — only the double-letter
        // discount applies on this side.
        assert_eq!(missing_cost(b"hello", 4), COST_DOUBLE);
        assert_eq!(missing_cost(b"make", 2), COST_EDIT);
    }

    #[test]
    fn openings_cover_the_reachable_first_letters() {
        // The typed letter, the transposed opening, the keys beside the typed
        // one, and whatever a word-initial rule could produce.
        let letters = |w: &str| {
            openings(w)
                .iter()
                .map(|o| o.prefix().as_bytes()[0])
                .collect::<Vec<_>>()
        };
        assert_eq!(letters("helo")[..2], [b'h', b'e']);
        assert!(letters("fone").contains(&b'p'), "f -> ph");
        assert!(letters("nife").contains(&b'k'), "n -> kn");
        // A doubled opening contributes its letter once — no `Transposed` run,
        // because the second letter is the first one again.
        assert_eq!(letters("aardvark")[0], b'a');
        assert!(!letters("aardvark")[1..].contains(&b'a'));
        // Nothing from the other side of the keyboard: a first letter that
        // explains nothing about where the hand was stays unreachable.
        assert!(!letters("helo").contains(&b'p'), "p is nowhere near h");
        assert!(!letters("helo").contains(&b'z'));
        // And each run only admits what it was opened for: the second-letter
        // run is for transposed openings and nothing else.
        let swap = openings("hte")[1];
        assert_eq!(swap.prefix(), "th");
        assert!(openings("fone")
            .iter()
            .any(|opening| opening.prefix() == "ph"));
    }

    #[test]
    fn the_rank_budget_forgives_length_and_cheapness_together() {
        // The loosening is for corrections that are both long and cheaply
        // explained; either one on its own leaves the budget where it was.
        let cheap = COST_DOUBLE + COST_SPELLING; // 125 — "occurance"
        assert!(cheap <= CHEAPLY_EXPLAINED && cheap > COST_EDIT);
        // Long and cheap: the full budget.
        assert_eq!(rank_budget(cheap, 20_000, LONG_ENOUGH_FOR_TWO), 20_000);
        // Cheap but short: halved, exactly as before.
        assert_eq!(
            rank_budget(cheap, 20_000, LONG_ENOUGH_FOR_TWO - 1),
            20_000 / DIST2_RANK_FACTOR
        );
        // Long but not cheap — two edits with nothing explaining them.
        assert_eq!(
            rank_budget(2 * COST_EDIT, 20_000, 12),
            20_000 / DIST2_RANK_FACTOR
        );
        // One edit and three edits are untouched at every length.
        assert_eq!(rank_budget(COST_EDIT, 20_000, 4), 20_000);
        assert_eq!(
            rank_budget(3 * COST_EDIT, 20_000, 14),
            20_000 / DIST3_RANK_FACTOR
        );
        // A word too short to be allowed two edits at all can never reach the
        // loosened branch, whatever the arithmetic here says.
        const { assert!(LONG_ENOUGH_FOR_TWO > DIST2_MIN_LEN) };
        const { assert!(CHEAPLY_EXPLAINED < 2 * COST_EDIT) };
    }

    #[test]
    fn base_opening_runs_stay_narrow_for_mistyped_first_keys() {
        // The broader changed-opening search is separate, so the original
        // unchanged, transposed and phonetic runs retain their narrow scope.
        let letters = |w: &str| {
            openings(w)
                .iter()
                .filter(|o| !matches!(o, Opening::Rotated(_)))
                .map(|o| o.prefix().as_bytes()[0])
                .collect::<Vec<_>>()
        };
        assert_eq!(letters("beed"), vec![b'b', b'e']);
        assert_eq!(letters("vusiness"), vec![b'v', b'u']);
    }

    #[test]
    fn a_fat_fingered_first_letter_is_reachable_but_only_when_paid_for() {
        let mut dp = Dp::default();
        // The whole cost of the slip: the neighbouring key plus the surcharge
        // for it landing on the opening.
        assert_eq!(
            dp.distance(b"beed", b"need", 10 * COST_EDIT),
            Some(COST_ADJACENT_ROW + COST_INITIAL)
        );
        // Which is more than one edit, so a short word can never afford it —
        // and short unknown words are overwhelmingly names.
        let d = dict(&["need"]);
        let f = freq(&[("need", 300)]);
        assert_eq!(fix("beed", d, f), None, "four letters buys one edit");
        // A word long enough for two edits can.
        let d = dict(&["computer"]);
        let f = freq(&[("computer", 900)]);
        assert_eq!(fix("xomputer", d, f).as_deref(), Some("computer"));
        // Eight-letter words can afford a distant opening when the rest matches.
        assert_eq!(fix("pomputer", d, f).as_deref(), Some("computer"));
        // Candidates still compete using their full edit cost and frequency.
        let d = dict(&["computer", "computed"]);
        let f = freq(&[("computer", 900), ("computed", 200)]);
        assert_eq!(fix("xomputed", d, f).as_deref(), Some("computed"));
    }
}

/// Calibration tests against the *real* embedded word lists. The unit tests
/// above pin the rules; these pin the tuning — the thresholds only mean
/// something in terms of the actual dictionary and corpus, and a change to
/// either can silently start rewriting people's names.
#[cfg(test)]
mod real_data {
    use crate::dictionary::{en_dict, en_freq};
    use crate::spell::correct_with;

    #[test]
    fn repairs_reviewed_misses_inflections_and_unranked_derivatives() {
        for (typed, intended) in [
            ("hte", "the"),
            ("excercise", "exercise"),
            ("conciousness", "consciousness"),
            ("cemetary", "cemetery"),
            ("committment", "commitment"),
            ("happend", "happened"),
            ("immediatly", "immediately"),
            ("indispensible", "indispensable"),
            ("irresistable", "irresistible"),
            ("langauge", "language"),
            ("millenium", "millennium"),
            ("noticable", "noticeable"),
            ("prefered", "preferred"),
            ("refered", "referred"),
            ("relevent", "relevant"),
            ("rythm", "rhythm"),
            ("seige", "siege"),
            ("tounge", "tongue"),
            ("twelth", "twelfth"),
            ("withdrawl", "withdrawal"),
            ("seperated", "separated"),
            ("accomodating", "accommodating"),
            ("committments", "commitments"),
            ("langauges", "languages"),
            ("mispelling", "misspelling"),
            ("mispelled", "misspelled"),
            ("disalow", "disallow"),
            ("mispell", "misspell"),
            ("acented", "accented"),
            ("unhelpfull", "unhelpful"),
            ("probeml", "problem"),
            ("ropblem", "problem"),
        ] {
            assert_eq!(fix(typed).as_deref(), Some(intended), "{typed}");
        }
        for word in [
            "publically",
            "miniscule",
            "calender",
            "dependant",
            "misspelling",
        ] {
            assert_eq!(fix(word), None, "valid word: {word}");
        }
    }

    /// The shipped defaults (`Config::from_env`).
    fn fix(word: &str) -> Option<String> {
        correct_with(
            word,
            en_dict(),
            en_freq(),
            crate::config::DEFAULT_SPELL_MIN_LEN,
            crate::config::DEFAULT_SPELL_MAX_RANK,
            crate::config::DEFAULT_SPELL_MAX_DIST,
        )
    }

    #[test]
    fn corrects_each_typo_class_at_the_start_middle_and_end() {
        for (typed, intended) in [
            ("xcomputer", "computer"),
            ("compxuter", "computer"),
            ("computerx", "computer"),
            ("ccomputer", "computer"),
            ("compuuter", "computer"),
            ("computerr", "computer"),
            ("ommunication", "communication"),
            ("commnication", "communication"),
            ("communicatio", "communication"),
            ("xomputer", "computer"),
            ("compiter", "computer"),
            ("computee", "computer"),
            ("ocmputer", "computer"),
            ("comptuer", "computer"),
            ("computre", "computer"),
        ] {
            assert_eq!(fix(typed).as_deref(), Some(intended), "{typed}");
            assert_eq!(
                correct_with(typed, en_dict(), en_freq(), 4, 50_000, 0),
                None
            );
        }
    }

    #[test]
    fn changed_openings_allow_immediate_extra_missing_and_transposed_letters() {
        for (typed, intended) in [
            ("xxcomputer", "computer"),
            ("xcxomputer", "computer"),
            ("xcoxmputer", "computer"),
            ("xocmputer", "computer"),
            ("xmoputer", "computer"),
            ("xcmputer", "computer"),
            ("xcoputer", "computer"),
            ("zoxmputer", "computer"),
            ("zeceive", "receive"),
        ] {
            assert_eq!(fix(typed).as_deref(), Some(intended), "{typed}");
            assert_eq!(
                correct_with(typed, en_dict(), en_freq(), 4, 50_000, 1),
                None
            );
            assert_eq!(correct_with(typed, en_dict(), en_freq(), 4, 50, 3), None);
        }
    }

    #[test]
    fn single_final_extras_keep_the_base_word_without_rewriting_names() {
        for (typed, intended) in [
            ("computerx", "computer"),
            ("communicationx", "communication"),
            ("governmentx", "government"),
            ("languagex", "language"),
            ("workx", "work"),
            ("makex", "make"),
            ("helpx", "help"),
        ] {
            assert_eq!(fix(typed).as_deref(), Some(intended), "{typed}");
            assert_eq!(
                correct_with(typed, en_dict(), en_freq(), 4, 50_000, 1).as_deref(),
                Some(intended),
                "one-edit spelling: {typed}"
            );
        }
        for word in [
            "yarden",
            "toml",
            "works",
            "makes",
            "helps",
            "computers",
            "government",
        ] {
            assert_eq!(fix(word), None, "{word}");
        }
    }

    #[test]
    fn fixes_everyday_typos() {
        for (typo, want) in [
            ("thos", "this"),
            ("helo", "hello"),
            ("hellp", "help"),
            ("recieve", "receive"),
            ("adress", "address"),
            ("seperate", "separate"),
            ("definately", "definitely"),
            ("becuase", "because"),
            ("freind", "friend"),
            ("thier", "their"),
            ("occured", "occurred"),
            ("tomorow", "tomorrow"),
            ("goverment", "government"),
            ("keyboad", "keyboard"),
            ("wiht", "with"),
            ("taht", "that"),
            ("fomr", "form"),
            ("abput", "about"),
        ] {
            assert_eq!(fix(typo).as_deref(), Some(want), "{typo}");
        }
    }

    #[test]
    fn fixes_fat_finger_typos() {
        // Slips of the hand rather than of the memory: a key caught on the way
        // past, or the one next to the one meant. None of these are spelling
        // mistakes — the writer knows the word — and what makes them reachable
        // is knowing which keys sit next to which.
        for (typo, want) in [
            ("worjk", "work"),
            ("mnake", "make"),
            ("tjhat", "that"),
            ("witjh", "with"),
            ("abnout", "about"),
            ("juest", "just"),
            ("alsdo", "also"),
            ("yearsd", "years"),
            ("thiunk", "think"),
            ("peopkle", "people"),
            ("conmputer", "computer"),
            ("becausse", "because"),
            // Substituting the neighbouring key rather than adding one.
            ("wprk", "work"),
            ("tjis", "this"),
            ("fimd", "find"),
            ("srill", "still"),
            ("differemt", "different"),
        ] {
            assert_eq!(fix(typo).as_deref(), Some(want), "{typo}");
        }
    }

    #[test]
    fn fixes_badly_mangled_words() {
        // The words a one-edit speller had to give up on: two or three slips in
        // the same word, which only the length-scaled budget can reach.
        for (typo, want) in [
            ("recieveing", "receiving"),
            ("seperatly", "separately"),
            ("begining", "beginning"),
            ("necesary", "necessary"),
            ("occassion", "occasion"),
            ("acheivment", "achievement"),
            ("emabrassed", "embarrassed"),
            ("comitte", "committee"),
            ("existance", "existence"),
            ("independant", "independent"),
        ] {
            assert_eq!(fix(typo).as_deref(), Some(want), "{typo}");
        }
    }

    #[test]
    fn fixes_spelling_confusions_a_letter_model_cannot_reach() {
        // The Brill–Moore rules earning their place: each of these is one
        // decision the writer made about how the word is spelled, and a
        // single-character model would have to buy it a letter at a time.
        for (typo, want) in [
            ("apparant", "apparent"),
            ("diferent", "different"),
            ("independance", "independence"),
            ("persistant", "persistent"),
            ("maintainance", "maintenance"),
            ("arguement", "argument"),
            ("concious", "conscious"),
            ("buisness", "business"),
            ("restaraunt", "restaurant"),
            // A rule plus a doubled "r", into a word (rank 19205) that the flat
            // two-edit rank budget used to hold just out of reach.
            ("occurance", "occurrence"),
            // The rules reach a phonetic respelling a letter model cannot:
            // "fisical" and "physical" share barely half their letters.
            ("fisical", "physical"),
        ] {
            assert_eq!(fix(typo).as_deref(), Some(want), "{typo}");
        }
    }

    #[test]
    fn two_edits_are_only_forgiven_when_they_are_the_kind_people_make() {
        // The pair that shows why the loosened two-edit budget is conditioned on
        // cost and not on length alone. Both are two edits into a word of about
        // ten letters, and both have a candidate in the same rank band —
        // "occurrence" at 19205, "restraint" at 14085.
        //
        // "occurance" gets there by a doubled letter and a suffix confusion
        // (125): things people systematically do, to a word they know. The
        // "restraint" reading of "restaraunt" gets there by moving letters that
        // were not wrong (165), and it is not the word anyone meant — so the
        // dearer, commoner "restaurant" (200, rank 1432) has to keep winning.
        assert_eq!(fix("occurance").as_deref(), Some("occurrence"));
        assert_eq!(fix("restaraunt").as_deref(), Some("restaurant"));
    }

    #[test]
    fn fixes_a_fat_fingered_first_letter() {
        // The hand was in the right place and landed one key over. These were
        // all unreachable while the opening was sacred, and none of them is a
        // word that could be confused with a name — they are long, and every
        // letter but the first is already right.
        for (typo, want) in [
            ("vecause", "because"),
            ("fovernment", "government"),
            ("sifferent", "different"),
            ("xomputer", "computer"),
            ("rhought", "thought"),
        ] {
            assert_eq!(fix(typo).as_deref(), Some(want), "{typo}");
        }
    }

    #[test]
    fn fixes_missing_and_extra_first_letters() {
        for (typo, want) in [
            ("omputer", "computer"),
            ("overnment", "government"),
            ("nformation", "information"),
            ("xkeyboard", "keyboard"),
            ("zcomputer", "computer"),
        ] {
            assert_eq!(fix(typo).as_deref(), Some(want), "{typo}");
            assert_eq!(
                correct_with(typo, en_dict(), en_freq(), 4, 20_000, 1),
                None,
                "conservative spelling: {typo}"
            );
        }
    }

    #[test]
    fn a_short_word_still_keeps_its_first_letter() {
        // The protection that mattered is intact where it mattered: a short
        // unknown token is overwhelmingly a name, and it cannot afford the
        // two-edit budget a first-letter slip costs.
        for word in ["vine", "hame", "sami", "gori", "nike"] {
            let fixed = fix(word);
            assert!(
                fixed.is_none_or(|w| w.as_bytes()[0] == word.as_bytes()[0]),
                "{word} lost its first letter"
            );
        }
    }

    #[test]
    fn leaves_names_and_shorthand_alone() {
        // A file makes real-world false-positive reports easy to add without
        // turning this test into a source-code edit.
        for word in include_str!("../../tests/data/false_positives.txt")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            assert_eq!(fix(word), None, "{word}");
        }
    }

    #[test]
    fn leaves_wrong_layout_gibberish_alone() {
        // The English reading of Hebrew words typed in the wrong layout
        // ("שלום", "מקלדת"). The layout pipeline handles these, and the
        // speller must not have an opinion about them.
        for word in ["akuo", "ykrbo", "nauscl"] {
            assert_eq!(fix(word), None, "{word}");
        }
    }

    #[test]
    fn punctuation_and_unicode_tokens_are_never_spelling_candidates() {
        // Property-style coverage over every ASCII punctuation byte, plus
        // representative non-ASCII scripts and combining characters.
        for byte in 0u8..=127 {
            if !byte.is_ascii_lowercase() {
                let token = format!("hell{}o", char::from(byte));
                assert_eq!(fix(&token), None, "byte {byte:#04x}");
            }
        }
        for token in [
            "héllo",
            "hello🙂",
            "שלום",
            "привет",
            "hello\u{301}",
            "don't",
            "hello-world",
        ] {
            assert_eq!(fix(token), None, "{token:?}");
        }
    }
}
