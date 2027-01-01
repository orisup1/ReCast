//! Auto-complete: finishing a word instead of fixing one.
//!
//! The other two pipelines are *corrections* — they wait for a finished word,
//! decide it is wrong, and rewrite it. This one is the opposite: the word is
//! not finished, nothing is wrong with it, and the user has explicitly asked
//! for the rest of it. That difference is why it lives outside `spell.rs` and
//! why it is allowed to be far less conservative: a completion the user did not
//! want cost them one keypress and is undone by another, while a wrong
//! autocorrect happens without being asked for.
//!
//! Two mechanisms, both keyed off the partial word in the buffer:
//!
//! * [`completions`] — press the completion key mid-word and the word is
//!   filled in. It returns a short *ordered list*, not a single answer, because
//!   the trigger key can be tapped again: the second tap swaps in the next
//!   candidate, and the last one hands back exactly what the user typed. That
//!   is what makes a wrong first guess cost a keypress instead of a deletion,
//!   and it is why the completer is allowed to guess at all. The frequency list
//!   is sorted, so "every common word starting with `hel`" is one contiguous
//!   run of it (see `Freq::for_each_with_prefix`) and ranking them is a short
//!   walk using a small embedded prefix index, with no allocation per rejected
//!   candidate.
//! * [`longest_abbreviation`] — abbreviations the user wrote down themselves in
//!   `<config>/recast/abbrev.txt`, expanded when the word is finished — or
//!   offered as the first completion, since a rule the user wrote by hand
//!   beats anything inferred from a corpus.
//!
//! It also owns the session [`suppress`] list: the words an undo
//! has taken back, which nothing may correct again until restart.

pub(crate) mod discovery;
pub(crate) mod phrases;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use crate::config::Config;
use crate::dictionary::{Dict, Freq};

/// Exact completion can use any tracked prefix. Expensive prefix-edit search
/// stays shorter; dictionary membership still protects long identifiers/URLs.
const MAX_PREFIX_LEN: usize = crate::types::MAX_WORD_KEYS - 1;
const MAX_EDITED_PREFIX_LEN: usize = 20;
/// Two-error recovery keeps the first two letters and at least four more typed
/// letters. Shorter prefixes remain exact or single-edit requests.
const TWO_EDIT_PREFIX_MIN: usize = 6;

/// Guesses per completion page before the caller can restore the typed prefix.
/// The bounded API returns one page; repeated explicit requests can use the full
/// pool without making undo require a long walk through every possible word.
pub const MAX_CANDIDATES: usize = 4;

/// Unranked dictionary words require a substantial, exact part of the word.
/// Short prefixes still rely on corpus evidence or explicitly curated vocabulary.
const RARE_PREFIX_MIN: usize = 5;
const RARE_SUFFIX_MAX: usize = 8;

/// Phrase evidence is local to one uninterrupted typing context, never persisted.
/// Two observations are required before a learned pair influences ranking.
#[derive(Clone, Default)]
pub(crate) struct PhraseContext {
    history: Arc<crate::intent::Context>,
    /// Only set on the worker's private snapshot for a single finished word.
    pub(crate) prepared: Option<Arc<crate::spell::Prepared>>,
    // Search workers share a snapshot. Index each word separately so a
    // candidate lookup can borrow both strings without allocating a tuple.
    pairs: Arc<HashMap<String, HashMap<String, u16>>>,
    pair_count: usize,
}

impl PhraseContext {
    #[cfg(test)]
    pub(crate) fn with_model(data: &'static str) -> Self {
        Self {
            history: Arc::new(crate::intent::Context::with_model(data)),
            ..Self::default()
        }
    }

    pub(crate) fn previous_word(&self) -> Option<&str> {
        self.history.previous_word()
    }

    fn clear_history(&mut self) {
        if let Some(history) = Arc::get_mut(&mut self.history) {
            history.clear();
        } else {
            self.history = Arc::new(self.history.empty_like());
        }
    }

    pub(crate) fn clear(&mut self) {
        self.clear_history();
        self.forget_learning();
    }

    #[cfg(test)]
    pub(crate) fn retain(&mut self, word: &str) {
        self.observe(word, true);
    }

    pub(crate) fn forget_learning(&mut self) {
        if self.pair_count != 0 {
            self.pairs = Arc::default();
            self.pair_count = 0;
        }
    }

    pub(crate) fn observe(&mut self, word: &str, learn: bool) {
        if !learn {
            self.forget_learning();
        }
        let word = word.to_lowercase();
        if word.is_empty()
            || word.chars().count() > MAX_PREFIX_LEN
            || !(word.chars().all(|c| c.is_ascii_lowercase())
                || word.chars().all(|c| ('א'..='ת').contains(&c)))
        {
            self.clear_history();
            return;
        }
        if let Some(previous) = self.history.previous_word().filter(|_| learn) {
            // A full snapshot cannot accept a new pair. Check first so a
            // worker holding the old snapshot cannot force a 256-pair copy.
            if self.pair_count < 256
                || self
                    .pairs
                    .get(previous)
                    .is_some_and(|row| row.contains_key(&word))
            {
                let pairs = Arc::make_mut(&mut self.pairs);
                if let Some(count) = pairs.get_mut(previous).and_then(|row| row.get_mut(&word)) {
                    *count = count.saturating_add(1);
                } else {
                    pairs
                        .entry(previous.to_owned())
                        .or_default()
                        .insert(word.clone(), 1);
                    self.pair_count += 1;
                }
            }
        }
        if let Some(history) = Arc::get_mut(&mut self.history) {
            history.observe(word);
        } else {
            self.history = Arc::new(self.history.advanced(word));
        }
    }

    fn previous_word_boost(&self, word: &str) -> f64 {
        let Some(previous) = self.previous_word() else {
            return 1.0;
        };
        let count = self
            .pairs
            .get(previous)
            .and_then(|row| row.get(word))
            .copied()
            .unwrap_or(0);
        let personal = if count < 2 {
            1.0
        } else {
            1.0 + f64::from(count.min(4)) / 2.0
        };
        let bundled = phrase_boost(previous, word);
        personal.max(bundled)
    }

    /// Preserve the established context evidence for automatic decisions.
    pub(crate) fn boost(&self, word: &str) -> f64 {
        (self.previous_word_boost(word) * self.history.factor(word)).clamp(0.25, 16.0)
    }

    // A conversational cue can settle a close score but cannot waive the
    // short-token protection or establish the language of a layout switch.
    pub(crate) fn spelling_weight(&self, word: &str) -> f64 {
        self.history.refine(word, self.boost(word))
    }

    /// Explicit offers can use all eligible measured bigrams. Overlapping
    /// one-word evidence is combined once before applying longer history.
    pub(crate) fn offer_boost(&self, word: &str) -> f64 {
        let weight = (self
            .previous_word_boost(word)
            .max(self.history.phrase_prior(word))
            * self.history.factor(word))
        .clamp(0.25, 16.0);
        self.history.refine(word, weight)
    }

    // Search must allow the same discount used when scoring, including in
    // calibration runs. Keep the ordinary pruning bound outside known phrases.
    pub(crate) fn max_context_discount(&self) -> f32 {
        if self.history.has_continuations() {
            crate::intent::threshold("continuation", CONTINUATION_DISCOUNT)
        } else {
            CONTEXT_LIMIT
        }
    }

    /// Bounded context cost shared by both automatic spelling models. Context
    /// may oppose a confident guess as well as support an ambiguous one.
    pub(crate) fn automatic_discount(&self, word: &str) -> f32 {
        if self.history.supports_continuation(word) {
            return self.max_context_discount();
        }
        let weight = self.history.refine_repetition(word, self.boost(word));
        (20.0 * weight.ln() as f32).clamp(-CONTEXT_LIMIT, CONTEXT_LIMIT)
    }
}

const CONTEXT_LIMIT: f32 = 8.0;
// A recognized continuation replaces ordinary evidence, never stacks with it.
// See continuation_report for the omission and transposition sweep.
pub(crate) const CONTINUATION_DISCOUNT: f32 = 32.0;

/// Curated and measured public phrase priors require no personal word pairs.
fn phrase_boost(previous: &str, word: &str) -> f64 {
    static PHRASES: OnceLock<HashMap<&'static str, Vec<(&'static str, f64)>>> = OnceLock::new();
    let phrases = PHRASES.get_or_init(|| {
        let mut map: HashMap<_, Vec<_>> = HashMap::new();
        for line in include_str!("phrases.tsv")
            .lines()
            .chain(include_str!("phrase_counts.tsv").lines())
            .filter(|line| !line.starts_with('#'))
        {
            let mut fields = line.split('\t');
            if let (Some(previous), Some(next), Some(weight)) =
                (fields.next(), fields.next(), fields.next())
            {
                if let Ok(weight) = weight.parse::<f64>() {
                    map.entry(previous).or_default().push((next, weight));
                }
            }
        }
        map
    });
    phrases.get(previous).map_or(1.0, |entries| {
        entries
            .iter()
            .filter(|(next, _)| *next == word)
            .map(|(_, weight)| *weight)
            .fold(1.0, f64::max)
    })
}

#[derive(Default)]
pub(crate) struct Ranking<'a> {
    pub context: Option<&'a PhraseContext>,
    pub offset: usize,
    pub exclude: Option<&'a str>,
    pub all: bool,
}

// Dictionary and saved words live through ranking. Only synthesized forms
// need storage before the user-visible choices are known.
type Candidate<'a> = (Cow<'a, str>, Score);

/// Frequency and retained personal evidence estimate likelihood. Edited prefixes
/// limit the influence of very common words. Letters saved give a bounded benefit after
/// accounting for cycle taps. Even one-letter completions retain their frequency
/// weight, so long suffixes cannot overwhelm common short words.
struct Score {
    saved: usize,
    weight: f64,
    rank: u32,
    fallback: bool,
}

impl Score {
    fn value(&self, taps: usize) -> f64 {
        let benefit = self.saved.saturating_sub(taps).min(4) as f64;
        (1.0 + 0.15 * benefit) * self.weight
    }
}

/// Completions to offer for the partial word `prefix`, best first.
///
/// Empty when there is nothing worth offering. The user's own abbreviation for
/// the prefix, if they defined one, always comes first.
#[cfg(test)]
pub fn completions(prefix: &str, dict: Dict, freq: Freq) -> Vec<String> {
    completions_in_context(prefix, dict, freq, None)
}

#[cfg(test)]
pub(crate) fn completions_in_context(
    prefix: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
) -> Vec<String> {
    completions_for_request(prefix, dict, freq, context, false)
}

/// Every eligible offer, for a caller that pages through choices on repeated requests.
/// The first page uses exactly the same ranking as the bounded completion API.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn all_completions_in_context(
    prefix: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
) -> Vec<String> {
    completions_for_request(prefix, dict, freq, context, true)
}

#[cfg(test)]
fn completions_for_request(
    prefix: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
    all: bool,
) -> Vec<String> {
    let expansion = expand(prefix);
    let words = completion_words_for_request(
        prefix,
        dict,
        freq,
        Ranking {
            context,
            offset: usize::from(expansion.is_some()),
            exclude: expansion.as_deref(),
            all,
        },
    );
    expansion.into_iter().chain(words).collect()
}

pub(crate) fn completion_words_for_request(
    prefix: &str,
    dict: Dict,
    freq: Freq,
    ranking: Ranking<'_>,
) -> Vec<String> {
    let cfg = Config::global();
    if !cfg.complete_enabled {
        return Vec::new();
    }
    completions_from(
        prefix,
        dict,
        freq,
        cfg.complete_min_len,
        cfg.complete_max_rank,
        &saved_words(prefix),
        ranking,
    )
}

/// Core of [`completions`] with the tuning knobs passed in, so tests don't
/// depend on the environment. Abbreviations are not consulted here.
///
/// A candidate must be a *longer* word than what was typed (completing a word
/// to itself is a no-op the caller shouldn't have to unwind), a dictionary word
/// — the frequency list is corpus-derived and full of junk tokens. Short prefixes
/// require frequency evidence or curated vocabulary; a long exact prefix can also
/// recover specific dictionary words outside the general frequency cutoff.
#[cfg(test)]
pub fn completions_with(
    prefix: &str,
    en_dict: Dict,
    en_freq: Freq,
    min_len: usize,
    max_rank: u32,
) -> Vec<String> {
    completions_from(
        prefix,
        en_dict,
        en_freq,
        min_len,
        max_rank,
        &[],
        Ranking::default(),
    )
}

fn edit_anchor(prefix: &str, len: usize) -> Option<&str> {
    if (TWO_EDIT_PREFIX_MIN..=MAX_EDITED_PREFIX_LEN).contains(&len) {
        prefix.char_indices().nth(2).map(|(end, _)| &prefix[..end])
    } else {
        None
    }
}

/// Reject unrelated entries before copying any strings out of the three
/// stores. Ranking can take the profile lock again, so never rank here.
fn saved_filter(prefix: &str) -> impl Fn(&str) -> bool + '_ {
    let len = prefix.chars().count();
    let english = prefix.is_ascii();
    let exact_only = english && !prefix.bytes().all(|c| c.is_ascii_lowercase());
    let edited = (3..=MAX_EDITED_PREFIX_LEN).contains(&len);
    let anchor = edit_anchor(prefix, len);
    let stems: Vec<_> = crate::dictionary::hebrew_prefix_splits(prefix)
        .map(|(_, stem)| stem)
        .filter(|stem| stem.chars().count() >= 2)
        .collect();
    // Both keyboard and Hebrew quotes are valid for the same spelling.
    let quoted = !english && prefix.contains(['\'', '"', '׳', '״']);
    move |word| {
        if exact_only {
            return word.starts_with(prefix);
        }
        if quoted {
            return word.chars().next() == prefix.chars().next();
        }
        if stems.iter().any(|stem| word.starts_with(stem)) {
            return true;
        }
        if !edited {
            return word.starts_with(prefix);
        }
        // A final deletion also admits all exact matches.
        anchor.is_some_and(|start| word.starts_with(start))
            || matches_edited_prefix(prefix, word, english)
    }
}

fn saved_words(prefix: &str) -> Vec<String> {
    let relevant = saved_filter(prefix);
    let mut words = crate::personal::completion_words(&relevant);
    if let Ok(list) = ignore_list().lock() {
        words.extend(list.iter().filter(|word| relevant(word)).cloned());
    }
    if let Ok(list) = learned_words().lock() {
        words.extend(
            list.iter()
                .filter(|(word, count)| **count >= LEARNED_MIN && relevant(word))
                .map(|(w, _)| w.clone()),
        );
    }
    words.sort_unstable();
    words.dedup();
    words
}

fn completions_from<'a>(
    prefix: &str,
    dict: Dict,
    freq: Freq,
    min_len: usize,
    max_rank: u32,
    saved: &'a [String],
    ranking: Ranking<'_>,
) -> Vec<String> {
    let len = prefix.chars().count();
    if prefix.is_empty() {
        return Vec::new();
    }
    if prefix.chars().any(|c| ('א'..='ת').contains(&c)) && prefix.contains(['\'', '"', '׳', '״'])
    {
        return hebrew_quote_completions(prefix, dict, freq, min_len, max_rank, saved, ranking);
    }
    if prefix.contains('\'') {
        return apostrophe_completions(prefix, dict, freq, min_len, max_rank, saved, ranking);
    }
    let english = prefix.chars().all(|c| c.is_ascii_lowercase());
    if len < min_len || len > MAX_PREFIX_LEN {
        return Vec::new();
    }
    if !(english || prefix.chars().all(|c| ('א'..='ת').contains(&c))) {
        // Saved identifiers can contain digits or punctuation. Only exact
        // saved matches are eligible; do not infer edits or dictionary words.
        if !prefix.bytes().all(|c| c.is_ascii_graphic()) {
            return Vec::new();
        }
        let candidates = saved
            .iter()
            .filter(|word| {
                word.starts_with(prefix)
                    && word.len() > len
                    && word.len() <= crate::types::MAX_WORD_KEYS
                    && word.bytes().all(|c| c.is_ascii_graphic())
                    && ranking.exclude != Some(word.as_str())
            })
            .map(|word| {
                let rank = freq.rank(word).unwrap_or(1_000);
                (
                    Cow::Borrowed(word.as_str()),
                    Score {
                        saved: word.len() - len,
                        rank,
                        fallback: false,
                        weight: f64::from(crate::personal::personal_boost(word))
                            * ranking
                                .context
                                .map_or(1.0, |context| context.offer_boost(word))
                            / (f64::from(rank) + 1.0),
                    },
                )
            })
            .collect();
        return ranked_completions(candidates, ranking.offset, ranking.all);
    }
    let mut candidates = HashMap::new();
    let candidate_len = |word: &str| {
        let word_len = word.chars().count();
        (word_len > len && word_len <= crate::types::MAX_WORD_KEYS && ranking.exclude != Some(word))
            .then_some(word_len)
    };
    let valid_saved = |word: &str| {
        word.chars().all(|c| {
            if english {
                c.is_ascii_graphic()
            } else {
                ('א'..='ת').contains(&c) || matches!(c, '\'' | '"' | '׳' | '״')
            }
        })
    };
    let mut consider =
        |word: Cow<'a, str>, rank: u32, explicit: bool, fallback: bool, penalty: f64| {
            let Some(word_len) = candidate_len(&word) else {
                return;
            };
            let std::collections::hash_map::Entry::Vacant(slot) = candidates.entry(word) else {
                return;
            };
            let word: &str = slot.key();
            if !explicit && !fallback && (rank > max_rank || !dict.contains(word)) {
                return;
            }
            let personal = f64::from(crate::personal::personal_boost(word));
            let context = ranking.context.map_or(1.0, |ctx| ctx.offer_boost(word));
            let weight = if word.starts_with(prefix) {
                // Give repeated local use and strong phrase evidence a vote even
                // when the corpus rarely sees the word. Keep weak cues proportional.
                let local = (personal - 1.0).max(0.0) / 250.0;
                let phrase = (context - 1.0).clamp(0.0, 3.0) / 600.0;
                personal * context / (f64::from(rank) + 1.0) + local + phrase
            } else {
                // A single changed letter can open a whole unrelated prefix run.
                // Smooth the head of the frequency distribution for edits only.
                // A rank-100 typo can still beat a rank-10,000 exact match.
                let opening = if word.chars().next() == prefix.chars().next() {
                    1.0
                } else {
                    0.25
                };
                opening * penalty * personal * context / (f64::from(rank) + 650.0)
            };
            slot.insert(Score {
                saved: word_len - len,
                weight,
                rank,
                fallback,
            });
        };
    let mut exact = false;
    // Register exact personal and curated matches before the corpus walk
    // deduplicates them. A rare corpus entry should never demote a saved word.
    for word in saved {
        if word.starts_with(prefix) && valid_saved(word) {
            exact |= len == 3 && candidate_len(word).is_some();
            consider(
                Cow::Borrowed(word),
                freq.rank(word).unwrap_or(1_000).min(1_000),
                true,
                false,
                1.0,
            );
        }
    }
    // Common written and technical terms are underrepresented in dialogue.
    // Keep these exact-only offers separate from automatic spelling and layout.
    let curated_min = if english { 4 } else { 3 };
    if len >= curated_min {
        Dict::new(include_str!("completion_words.txt")).for_each_with_prefix(prefix, |word| {
            let rank = freq.rank(word);
            if rank.is_none_or(|rank| rank <= max_rank) {
                exact |= len == 3 && candidate_len(word).is_some();
                consider(
                    Cow::Borrowed(word),
                    rank.unwrap_or(8_000).min(8_000),
                    true,
                    false,
                    1.0,
                );
            }
        });
    }
    // Exact and edited matches compete in the same pool. A typo needs much
    // stronger frequency evidence to beat an equally useful exact match.
    // Editing a three-letter prefix is too ambiguous to compete with an exact
    // offer. Keep short-prefix recovery only when there is no exact candidate.
    if len == 3 && !exact {
        freq.visit_prefix(prefix, |word, rank| {
            exact = rank <= max_rank && candidate_len(word).is_some() && dict.contains(word);
            !exact
        });
        if english && !exact {
            technical_words().for_each_with_prefix(prefix, |word| {
                exact |= candidate_len(word).is_some() && dict.contains(word);
            });
        }
    }
    let edited = !exact && (3..=MAX_EDITED_PREFIX_LEN).contains(&len);
    let mut visit = |matching: &str| {
        freq.for_each_with_prefix(matching, |word, rank| {
            consider(Cow::Borrowed(word), rank, false, false, 0.1);
        });
    };
    let anchor = edit_anchor(prefix, len);
    let mut letters = ['\0'; MAX_EDITED_PREFIX_LEN];
    if edited {
        // For long prefixes we already visit every word with the first two
        // letters intact. Only generate edits that can change that opening.
        visit_edited_prefixes(
            prefix,
            english,
            if anchor.is_some() { 2 } else { len },
            visit,
        );
        if let Some(anchor) = anchor {
            for (slot, letter) in letters.iter_mut().zip(prefix.chars()) {
                *slot = letter;
            }
            freq.for_each_with_prefix(anchor, |word, rank| {
                if rank > max_rank || word.chars().count() <= len {
                    return;
                }
                let penalty = if matches_edited_prefix(prefix, word, english) {
                    0.1
                } else if within_two_prefix_edits(&letters[..len], word) {
                    0.01
                } else {
                    return;
                };
                consider(Cow::Borrowed(word), rank, false, false, penalty);
            });
        }
        for word in saved {
            if !word.starts_with(prefix)
                && matches_edited_prefix(prefix, word, english)
                && valid_saved(word)
            {
                consider(
                    Cow::Borrowed(word),
                    freq.rank(word).unwrap_or(1_000),
                    true,
                    false,
                    0.1,
                );
            }
        }
    } else {
        visit(prefix);
    }
    if english {
        // One pass over the small reviewed list avoids a binary search for
        // each possible edit. Exact requests still use a single sorted run.
        technical_words().for_each_with_prefix(if edited { "" } else { prefix }, |word| {
            if (!edited || matches_edited_prefix(prefix, word, true)) && dict.contains(word) {
                consider(
                    Cow::Borrowed(word),
                    freq.rank(word).unwrap_or(20_000),
                    false,
                    !word.starts_with(prefix) || len < 4,
                    0.1,
                );
            }
        });
    }
    if let Some(anchor) = anchor {
        let typed = &letters[..len];
        for word in saved {
            if word.starts_with(anchor)
                && word.chars().all(|c| {
                    if english {
                        c.is_ascii_graphic()
                    } else {
                        ('א'..='ת').contains(&c)
                    }
                })
                && within_two_prefix_edits(typed, word)
            {
                consider(
                    Cow::Borrowed(word),
                    freq.rank(word).unwrap_or(1_000),
                    true,
                    false,
                    0.01,
                );
            }
        }
        if english {
            technical_words().for_each_with_prefix(anchor, |word| {
                if dict.contains(word) && within_two_prefix_edits(typed, word) {
                    consider(
                        Cow::Borrowed(word),
                        freq.rank(word).unwrap_or(20_000),
                        false,
                        true,
                        0.01,
                    );
                }
            });
        }
    }
    if len >= RARE_PREFIX_MIN {
        // Dictionary-only fallback never edits the prefix or infers a new form.
        // Requiring at least half the word and a bounded suffix keeps this useful
        // for specific requests without flooding short-prefix completion.
        dict.for_each_with_prefix(prefix, |word| {
            let word_len = word.chars().count();
            if word_len <= len * 2
                && word_len.saturating_sub(len) <= RARE_SUFFIX_MAX
                && word.chars().all(|c| {
                    if english {
                        c.is_ascii_lowercase()
                    } else {
                        ('א'..='ת').contains(&c)
                    }
                })
            {
                consider(
                    Cow::Borrowed(word),
                    freq.rank(word).unwrap_or(50_000),
                    false,
                    true,
                    1.0,
                );
            }
        });
    }
    if !english {
        // Productive Hebrew prefixes need not have a separately listed full
        // form. Infer only exact matches from the supported prefix grammar and
        // a dictionary stem, after directly attested candidates.
        for (attached, stem_prefix) in crate::dictionary::hebrew_prefix_splits(prefix) {
            let stem_len = stem_prefix.chars().count();
            if stem_len < 2 {
                continue;
            }
            let mut inferred = |stem: &str, rank: u32| {
                if stem.chars().count() >= 3 && stem.chars().all(|c| ('א'..='ת').contains(&c)) {
                    consider(
                        Cow::Owned(format!("{attached}{stem}")),
                        rank,
                        false,
                        true,
                        1.0,
                    );
                }
            };
            freq.for_each_with_prefix(stem_prefix, |stem, rank| {
                if rank <= max_rank && dict.contains(stem) {
                    inferred(stem, rank);
                }
            });
            for stem in saved {
                if stem.starts_with(stem_prefix) {
                    inferred(stem, freq.rank(stem).unwrap_or(1_000));
                }
            }
            if stem_len >= RARE_PREFIX_MIN {
                dict.for_each_with_prefix(stem_prefix, |stem| {
                    let word_len = stem.chars().count();
                    if word_len <= stem_len * 2
                        && word_len.saturating_sub(stem_len) <= RARE_SUFFIX_MAX
                    {
                        inferred(stem, freq.rank(stem).unwrap_or(50_000));
                    }
                });
            }
        }
    }
    let mut out = ranked_completions(
        candidates.into_iter().collect(),
        ranking.offset,
        ranking.all,
    );
    if ranking.all {
        // Keep the established ranking, then make the entire exact dictionary
        // run reachable through paging, even without corpus frequency evidence.
        let mut seen: HashSet<String> = out.iter().cloned().collect();
        let mut append = |word: String| {
            if word.chars().count() > len
                && word.chars().count() <= crate::types::MAX_WORD_KEYS
                && ranking.exclude != Some(word.as_str())
                && word.chars().all(|c| {
                    if english {
                        c.is_ascii_lowercase()
                    } else {
                        ('א'..='ת').contains(&c) || matches!(c, '\'' | '"')
                    }
                })
                && seen.insert(word.clone())
            {
                out.push(word);
            }
        };
        dict.for_each_with_prefix(prefix, |word| append(word.to_owned()));
        if !english {
            for (attached, stem_prefix) in crate::dictionary::hebrew_prefix_splits(prefix) {
                if stem_prefix.chars().count() >= 2 {
                    dict.for_each_with_prefix(stem_prefix, |stem| {
                        if stem.chars().count() >= 3 {
                            append(format!("{attached}{stem}"));
                        }
                    });
                }
            }
        }
    }
    out
}

/// Search only at a mismatch. Each branch spends one of two edits, so
/// there are at most 1 + 4 + 16 calls. Matching letters and the unfinished
/// suffix are free. A swap consumes both letters, just as in the alignment.
fn within_two_prefix_edits(typed: &[char], word: &str) -> bool {
    fn fits(mut typed: &[char], mut word: &str, edits: usize) -> bool {
        while typed.len() > edits {
            let mut letters = word.chars();
            let Some(actual) = letters.next() else {
                return false;
            };
            let tail = letters.as_str();
            if typed[0] != actual {
                return edits > 0
                    && (fits(&typed[1..], tail, edits - 1)
                        || fits(&typed[1..], word, edits - 1)
                        || fits(typed, tail, edits - 1)
                        || (typed[1] == actual
                            && letters.next() == Some(typed[0])
                            && fits(&typed[2..], letters.as_str(), edits - 1)));
            }
            typed = &typed[1..];
            word = tail;
        }
        // Delete the remaining typed letters, if any.
        true
    }
    fits(typed, word, 2)
}

fn technical_words() -> Dict {
    Dict::new(recast_data::EN_TECH)
}

/// Quoted Hebrew words are exact dictionary lookups, not English suffix forms.
/// Preserve the quote characters emitted by the user's keyboard.
fn hebrew_quote_completions(
    prefix: &str,
    dict: Dict,
    freq: Freq,
    min_len: usize,
    max_rank: u32,
    saved: &[String],
    ranking: Ranking<'_>,
) -> Vec<String> {
    let len = prefix.chars().count();
    if !(min_len..=MAX_PREFIX_LEN).contains(&len)
        || !prefix
            .chars()
            .all(|c| ('א'..='ת').contains(&c) || matches!(c, '\'' | '"' | '׳' | '״'))
        || !prefix.starts_with(|c: char| ('א'..='ת').contains(&c))
    {
        return Vec::new();
    }
    let canonical = crate::dictionary::quotes::canonical(prefix);
    let single = if prefix.contains('׳') { "׳" } else { "'" };
    let double = if prefix.contains('״') { "״" } else { "\"" };
    let mut candidates = HashMap::new();
    let mut consider = |word: &str, explicit: bool| {
        let word = crate::dictionary::quotes::canonical(word);
        if !word.starts_with(canonical.as_ref())
            || word.chars().count() <= len
            || word.chars().count() > crate::types::MAX_WORD_KEYS
            || !word
                .chars()
                .all(|c| ('א'..='ת').contains(&c) || matches!(c, '\'' | '"'))
        {
            return;
        }
        let rank = freq.rank(&word);
        if !explicit && !ranking.all && rank.is_none_or(|rank| rank > max_rank) {
            return;
        }
        let suffix = word[canonical.len()..]
            .replace('\'', single)
            .replace('"', double);
        let word = format!("{prefix}{suffix}");
        if ranking.exclude == Some(word.as_str()) {
            return;
        }
        let fallback = !explicit && rank.is_none_or(|rank| rank > max_rank);
        let rank = rank.unwrap_or(if explicit { 1_000 } else { 100_000 });
        let weight = f64::from(crate::personal::personal_boost(&word))
            * ranking
                .context
                .map_or(1.0, |context| context.offer_boost(&word))
            / (f64::from(rank) + 1.0);
        let saved = word.chars().count() - len;
        candidates.insert(
            Cow::Owned(word),
            Score {
                saved,
                weight,
                rank,
                fallback,
            },
        );
    };
    dict.for_each_with_prefix(&canonical, |word| consider(word, false));
    for word in saved {
        consider(word, true);
    }
    ranked_completions(
        candidates.into_iter().collect(),
        ranking.offset,
        ranking.all,
    )
}

/// Complete supported English suffixes and explicitly saved apostrophe names.
/// Dictionary and frequency evidence validate inferred forms.
fn apostrophe_completions(
    prefix: &str,
    dict: Dict,
    freq: Freq,
    min_len: usize,
    max_rank: u32,
    saved: &[String],
    ranking: Ranking<'_>,
) -> Vec<String> {
    let Some((stem, partial)) = prefix.split_once('\'') else {
        return Vec::new();
    };
    let valid_parts = |word: &str| {
        word.strip_suffix('\'')
            .unwrap_or(word)
            .split('\'')
            .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_graphic()))
    };
    if !(min_len..=MAX_PREFIX_LEN).contains(&prefix.len()) || !valid_parts(prefix) {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    for suffix in ["t", "s", "ll", "re", "ve", "d", "m"] {
        if !suffix.starts_with(partial) || suffix.len() == partial.len() {
            continue;
        }
        let word = format!("{stem}'{suffix}");
        if word.len() > crate::types::MAX_WORD_KEYS || ranking.exclude == Some(word.as_str()) {
            continue;
        }
        let direct_rank = crate::spell::apostrophe_form_rank(&word, dict, freq);
        let Some(rank) = direct_rank.filter(|rank| *rank <= max_rank).or_else(|| {
            (ranking.all
                && suffix == "s"
                && crate::dictionary::english_form(&word).is_some()
                && dict.contains(stem)
                && !saved.contains(&word))
            .then_some(100_000)
        }) else {
            continue;
        };
        let weight = f64::from(crate::personal::personal_boost(&word))
            * ranking
                .context
                .map_or(1.0, |context| context.offer_boost(&word))
            / (f64::from(rank) + 1.0);
        let saved = word.len() - prefix.len();
        candidates.push((
            Cow::Owned(word),
            Score {
                saved,
                weight,
                rank,
                fallback: direct_rank.is_none_or(|rank| rank > max_rank),
            },
        ));
    }
    for word in saved {
        if word.len() <= prefix.len()
            || word.len() > crate::types::MAX_WORD_KEYS
            || !word.starts_with(prefix)
            || !valid_parts(word)
            || ranking.exclude == Some(word.as_str())
            || candidates.iter().any(|(candidate, _)| candidate == word)
        {
            continue;
        }
        let rank = crate::spell::apostrophe_form_rank(word, dict, freq)
            .or_else(|| freq.rank(word))
            .unwrap_or(1_000);
        candidates.push((
            Cow::Borrowed(word.as_str()),
            Score {
                saved: word.len() - prefix.len(),
                weight: f64::from(crate::personal::personal_boost(word))
                    * ranking
                        .context
                        .map_or(1.0, |context| context.offer_boost(word))
                    / (f64::from(rank) + 1.0),
                rank,
                fallback: false,
            },
        ));
    }
    ranked_completions(candidates, ranking.offset, ranking.all)
}

fn candidate_order(
    (a_word, a): &Candidate<'_>,
    (b_word, b): &Candidate<'_>,
    taps: usize,
) -> std::cmp::Ordering {
    b.fallback
        .cmp(&a.fallback)
        .then_with(|| a.value(taps).total_cmp(&b.value(taps)))
        .then_with(|| a.weight.total_cmp(&b.weight))
        .then_with(|| b.rank.cmp(&a.rank))
        .then_with(|| b.saved.cmp(&a.saved))
        .then_with(|| b_word.cmp(a_word))
}

fn ranked_completions(mut candidates: Vec<Candidate<'_>>, offset: usize, all: bool) -> Vec<String> {
    let limit = if all {
        candidates.len()
    } else {
        MAX_CANDIDATES
    };
    let mut out = Vec::with_capacity(limit.min(candidates.len()));
    // Scores stop changing once taps exceed every saved suffix. At most
    // MAX_WORD_KEYS linear selections are needed; the remainder sorts once.
    let changing_slots = candidates
        .iter()
        .map(|(_, score)| score.saved)
        .max()
        .unwrap_or(0)
        .saturating_sub(offset)
        .max(MAX_CANDIDATES)
        .min(limit);
    for slot in 0..changing_slots {
        let taps = offset + slot + 1;
        let Some((index, _)) = candidates
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| candidate_order(a, b, taps))
        else {
            break;
        };
        let (word, _) = candidates.swap_remove(index);
        out.push(word.into_owned());
    }
    if all {
        candidates.sort_unstable_by(|a, b| candidate_order(b, a, usize::MAX));
        out.extend(candidates.into_iter().map(|(word, _)| word.into_owned()));
    }
    out
}

/// Stream sorted runs from one reusable buffer. Repeated letters may visit
/// a run twice, but the candidate map already deduplicates overlapping runs.
fn visit_edited_prefixes(
    prefix: &str,
    english: bool,
    positions: usize,
    mut visit: impl FnMut(&str),
) {
    let alphabet = if english { 'a'..='z' } else { 'א'..='ת' };
    let mut run = String::with_capacity(prefix.len() + 2);
    for (index, current) in prefix.char_indices().take(positions) {
        let tail = &prefix[index..];
        let after = &tail[current.len_utf8()..];
        run.clear();
        run.push_str(&prefix[..index]);
        run.push_str(after);
        visit(&run);
        // The last deletion covers all changes to the unfinished ending.
        let Some(next) = after.chars().next() else {
            break;
        };
        if current != next {
            run.truncate(index);
            run.push(next);
            run.push(current);
            run.push_str(&after[next.len_utf8()..]);
            visit(&run);
        }
        for letter in alphabet.clone() {
            run.truncate(index);
            run.push(letter);
            run.push_str(tail);
            visit(&run);
            if letter != current {
                run.truncate(index + letter.len_utf8());
                run.push_str(after);
                visit(&run);
            }
        }
    }
}

/// Match a saved or technical word directly at its first mismatch. Only an
/// alphabet letter can be inserted or substituted in a generated run.
fn matches_edited_prefix(prefix: &str, word: &str, english: bool) -> bool {
    let mut rest = word;
    for (i, typed) in prefix.char_indices() {
        let after = &prefix[i + typed.len_utf8()..];
        if after.is_empty() {
            return true;
        }
        let Some(actual) = rest.chars().next() else {
            return false;
        };
        let remaining = &rest[actual.len_utf8()..];
        if actual != typed {
            let letter = if english {
                actual.is_ascii_lowercase()
            } else {
                ('א'..='ת').contains(&actual)
            };
            return rest.starts_with(after)
                || (letter
                    && (remaining.starts_with(after) || remaining.starts_with(&prefix[i..])))
                || after
                    .strip_prefix(actual)
                    .zip(remaining.strip_prefix(typed))
                    .is_some_and(|(suffix, candidate)| candidate.starts_with(suffix));
        }
        rest = remaining;
    }
    true
}

// Independent materialized reference for variant and membership tests.
#[cfg(test)]
fn edited_prefixes(prefix: &str, english: bool) -> HashSet<String> {
    let alphabet = if english {
        "abcdefghijklmnopqrstuvwxyz"
    } else {
        "אבגדהוזחטיךכלםמןנסעףפץצקרשת"
    };
    let mut variants = HashSet::new();
    for (index, current) in prefix.char_indices() {
        let before = &prefix[..index];
        let after = &prefix[index + current.len_utf8()..];
        variants.insert(format!("{before}{after}"));
        // Deleting the final letter already covers the exact prefix, every
        // final substitution, and insertions on either side of that letter.
        let Some(next) = after.chars().next() else {
            break;
        };
        if current != next {
            let rest = &after[next.len_utf8()..];
            variants.insert(format!("{before}{next}{current}{rest}"));
        }
        for letter in alphabet.chars() {
            let tail = &prefix[index..];
            variants.insert(format!("{before}{letter}{tail}"));
            if letter != current {
                variants.insert(format!("{before}{letter}{after}"));
            }
        }
    }
    variants
}

/// The expansion configured for `word`, if the user defined one.
///
/// Matching is case-insensitive on the key; the expansion is reproduced exactly
/// as written, and the caller re-applies the capitalization the user typed.
#[cfg(test)]
pub fn expand(word: &str) -> Option<String> {
    if !Config::global().complete_enabled || word.is_empty() {
        return None;
    }
    abbreviation(word)
}

/// Match the longest configured key before the token's trailing punctuation.
pub(crate) fn longest_abbreviation(text: &str, minimum_end: usize) -> Option<(usize, String)> {
    if !Config::global().complete_enabled {
        return None;
    }
    configured_abbreviation(text, minimum_end)
}

/// Inspect saved rules even when expansion is disabled.
pub(crate) fn configured_abbreviation(text: &str, minimum_end: usize) -> Option<(usize, String)> {
    let table = abbreviations().lock().ok()?;
    matching_abbreviation(&table, text, minimum_end)
        .map(|(end, expansion)| (end, expansion.to_owned()))
}

/// Selection rescue protects shortcuts without copying their expansions.
pub(crate) fn has_abbreviation(text: &str, minimum_end: usize) -> bool {
    abbreviations()
        .lock()
        .is_ok_and(|table| matching_abbreviation(&table, text, minimum_end).is_some())
}

fn matching_abbreviation<'a>(
    table: &'a HashMap<String, String>,
    text: &str,
    minimum_end: usize,
) -> Option<(usize, &'a str)> {
    if table.is_empty() {
        return None;
    }
    std::iter::once(text.len())
        .chain(text.char_indices().rev().map(|(index, _)| index))
        .take_while(|&end| end >= minimum_end)
        .find_map(|end| {
            table
                .get(fold_for_lookup(&text[..end]).as_ref())
                .map(|expansion| (end, expansion.as_str()))
        })
}

/// The expansion the user defined for `key`, if any.
#[cfg(test)]
fn abbreviation(key: &str) -> Option<String> {
    abbreviations()
        .lock()
        .ok()?
        .get(&key.to_lowercase())
        .cloned()
}

// Most readings are already lowercase. Keep the common rule lookup borrowed.
pub(crate) fn fold_for_lookup(word: &str) -> Cow<'_, str> {
    if word
        .chars()
        .all(|c| (c.is_ascii() && !c.is_ascii_uppercase()) || ('א'..='ת').contains(&c))
    {
        word.into()
    } else {
        word.to_lowercase().into()
    }
}

/// Whether the user has declared `word` off limits in
/// `<config>/recast/ignore.txt` — one token per line, `#` for comments.
///
/// The wider the speller's edit budget gets, the more jargon it can reach: an
/// eight-letter token two slips from a top-few-thousand word is exactly what it
/// is built to fix, and `hostname` is exactly that shape. Rather than tune the
/// thresholds until nobody's vocabulary is served, this is the escape hatch for
/// the handful of words each user actually types.
pub fn ignored(word: &str) -> bool {
    let word = word.trim();
    ignore_list()
        .lock()
        .is_ok_and(|list| !list.is_empty() && list.contains(fold_for_lookup(word).as_ref()))
}

/// Clear test fixtures from suppression, learning, and ignored-word lists.
/// Production list changes go through the word-rule editor.
#[cfg(test)]
pub fn unlist(word: &str) {
    let word = word.to_lowercase();
    if let Ok(mut set) = suppressed_words().lock() {
        set.remove(&word);
    }
    // Clear learned counts as well as session suppression.
    unlearn(&word);
    let was_in_file = ignore_list()
        .lock()
        .map(|mut list| list.remove(&word))
        .unwrap_or(false);
    if was_in_file {
        remove_from_ignore_file(&word);
    }
}

/// Drop every line of `ignore.txt` that is `word`, keeping the rest verbatim.
#[cfg(test)]
fn remove_from_ignore_file(word: &str) {
    let Some(path) = user_path("ignore.txt") else {
        return;
    };
    remove_from_ignore_path(&path, word);
}

#[cfg(test)]
fn remove_from_ignore_path(path: &std::path::Path, word: &str) {
    let Ok(text) = crate::settings::read_user_text(path) else {
        return;
    };
    // Preserve managed symlinks and never follow an existing temporary file.
    let _ = crate::settings::write_atomic(path, &without_word(&text, word));
}

/// `text` without the lines that list `word`. Everything else — comments,
/// blanks, spacing, the other entries — is copied through exactly as written:
/// this is the user's file, and the gesture has a mandate for one line of it.
#[cfg(test)]
fn without_word(text: &str, word: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim();
        // A comment is never a listing, whatever it says.
        if !trimmed.starts_with('#') && trimmed.to_lowercase() == word {
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

// ─────────────────────────────────────────────────────────────────────────────
// What the undo gesture teaches, kept past the end of the session
// ─────────────────────────────────────────────────────────────────────────────

/// How many undos of the same word retire it for good.
///
/// Legacy count-file threshold, retained for saved word-rule compatibility.
/// Undo gestures no longer create or increment persistent exceptions.
const LEARNED_MIN: u32 = 2;

/// Existing saved exceptions remain editable through the word-rule editor.
fn learned_words() -> &'static Mutex<HashMap<String, u32>> {
    static WORDS: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    WORDS.get_or_init(|| Mutex::new(parse_learned(&read_user_file(LEARNED_FILE))))
}

/// `<config dir>/learned.txt` — beside `ignore.txt`, and the same idea kept by
/// hand rather than by gesture.
const LEARNED_FILE: &str = "learned.txt";

/// One `word<TAB>count` per line, `#` starting a comment. A line without a
/// count, or with one that does not parse, is read as a single undo — the file
/// is meant to be editable, and "just put the word in" should work.
fn parse_learned(text: &str) -> HashMap<String, u32> {
    let mut counts = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (word, count) = match line.split_once('\t') {
            Some((word, count)) => (word.trim(), count.trim().parse().unwrap_or(1)),
            None => (line, 1),
        };
        if !word.is_empty() {
            counts.insert(word.to_lowercase(), count);
        }
    }
    counts
}

/// Serialise the counts, newest-largest first so the file reads as a list of
/// what the user most disagrees with.
fn learned_text(counts: &HashMap<String, u32>) -> String {
    let mut entries: Vec<_> = counts.iter().collect();
    entries.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let mut out = String::from(
        "# Saved word exceptions in the legacy count format.\n\
         # Undo does not add entries; edit exceptions through Word rules.\n",
    );
    for (word, count) in entries {
        out.push_str(word);
        out.push('\t');
        out.push_str(&count.to_string());
        out.push('\n');
    }
    out
}

/// Seed historical count-file fixtures. Production undo never calls this.
#[cfg(test)]
pub fn seed_legacy_undo(word: &str) {
    let word = word.trim().to_lowercase();
    if word.is_empty() {
        return;
    }
    let _edit = crate::types::lock_forgiving(&RULE_EDITS);
    let Ok(mut counts) = learned_words().lock() else {
        return;
    };
    // The engine releases its injection gate before saving. A newer unlist
    // must win over an undo worker that has not reached persistence yet.
    // Check under the counts lock so a concurrent unlearn removes our update.
    if !suppressed(&word) {
        return;
    }
    let count = counts.entry(word).or_insert(0);
    *count = count.saturating_add(1);
    write_learned(&counts);
}

/// Clear learned counts between independent test scenarios.
#[cfg(test)]
fn unlearn(word: &str) {
    let _edit = crate::types::lock_forgiving(&RULE_EDITS);
    let Ok(mut counts) = learned_words().lock() else {
        return;
    };
    if counts.remove(word).is_some() {
        write_learned(&counts);
    }
}

/// Whether `word` has been undone often enough to be left alone for good.
pub fn learned(word: &str) -> bool {
    learned_words().lock().is_ok_and(|counts| {
        !counts.is_empty()
            && counts
                .get(fold_for_lookup(word).as_ref())
                .is_some_and(|n| *n >= LEARNED_MIN)
    })
}

/// Replace `learned.txt` with `counts`, via a temporary file and a rename so an
/// interrupted write cannot leave a truncated list behind.
///
/// Unlike `ignore.txt` this file is entirely ours, so it is rewritten wholesale
/// rather than appended to a line at a time — there is no user formatting to
/// preserve.
#[cfg(test)]
fn write_learned(counts: &HashMap<String, u32>) {
    let Some(path) = user_path(LEARNED_FILE) else {
        return;
    };
    let _ = crate::settings::write_atomic(&path, &learned_text(counts));
}

/// Words the user has taken back with the undo gesture this session.
///
/// Undo has to do more than put the letters back. A correction is a *function*
/// of what was typed: retype the same word and the same pipeline reaches the
/// same conclusion, so an undo that only rewrites the screen leaves the user on
/// a treadmill — which is what made the previous escape hatch (edit
/// `ignore.txt`, restart the daemon) the only real one. Undoing a word
/// therefore also retires it: it stays protected until resumed, evicted or restarted.
///
/// Deliberately not persisted: this is the list you land on by reflex, and
/// `ignore.txt` is the one you land on by deciding. [`unlist`] clears entries
/// from both.
fn suppressed_words() -> &'static Mutex<SuppressList> {
    static WORDS: OnceLock<Mutex<SuppressList>> = OnceLock::new();
    WORDS.get_or_init(|| Mutex::new(SuppressList::default()))
}

/// How many undone words are remembered at once.
///
/// The list grew without limit before: every undo added an entry and only the
/// explicit un-ignore gesture ever removed one, so a long-running daemon —
/// which is how this program is meant to run, for weeks — accumulated a word
/// per undo forever. Nothing here is worth unbounded memory.
///
/// 256 is far past what the list is for. It exists so that a word you just
/// took back is not corrected again on the next line; a word you undid two
/// hundred words ago and have not typed since is one `ignore.txt` should be
/// holding instead, which is the gesture's other half.
const MAX_SUPPRESSED: usize = 256;

/// Undone words, newest kept: a set for the lookup, and the order they arrived
/// in so the oldest can be dropped once the list is full.
#[derive(Default)]
struct SuppressList {
    set: HashSet<String>,
    order: std::collections::VecDeque<String>,
}

impl SuppressList {
    fn insert(&mut self, word: String) {
        if !self.set.insert(word.clone()) {
            return; // already listed; leave its position alone
        }
        self.order.push_back(word);
        while self.order.len() > MAX_SUPPRESSED {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    // Check at most MAX_SUPPRESSED entries, even on large rule edits.
    fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.set.retain(|word| keep(word));
        self.order.retain(|word| self.set.contains(word));
    }

    fn remove(&mut self, word: &str) {
        self.retain(|entry| entry != word);
    }

    fn contains(&self, word: &str) -> bool {
        !self.set.is_empty() && self.set.contains(fold_for_lookup(word).as_ref())
    }
}

/// Stop correcting `word` for the rest of the session (see
/// [`suppressed_words`]). Called by the undo gesture with the reading the user
/// actually typed.
pub fn suppress(word: &str) {
    if word.is_empty() {
        return;
    }
    if let Ok(mut set) = suppressed_words().lock() {
        set.insert(word.to_lowercase());
    }
}

/// Release only the in-memory exception created by undo. Persistent user
/// rules retain their own controls and never change as a side effect.
pub fn resume_word(word: &str) {
    crate::types::lock_forgiving(suppressed_words()).remove(&word.to_lowercase());
}

/// Whether `word` is currently protected by a session undo.
pub fn suppressed(word: &str) -> bool {
    suppressed_words()
        .lock()
        .is_ok_and(|set| set.contains(word))
}

/// Path of a user list: `<config dir>/recast/<name>`.
pub fn user_path(name: &str) -> Option<std::path::PathBuf> {
    Some(config_dir()?.join(name))
}

/// Where ReCast keeps the user's files — `~/.config/recast` and its
/// per-OS equivalents.
#[cfg(not(test))]
pub fn config_dir() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("recast"))
}

// Tests exercise undo's persistence too; never read or modify the real lists.
#[cfg(test)]
pub fn config_dir() -> Option<std::path::PathBuf> {
    static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
    Some(
        DIR.get_or_init(|| {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            std::env::temp_dir().join(format!("recast-tests-{}-{unique}", std::process::id()))
        })
        .clone(),
    )
}

/// The ignore list, read from disk on first use. Behind a `Mutex` rather than
/// straight in a `OnceLock` because it is not immutable for the life of the
/// process: [`set_word_ignored`] changes entries,
/// and [`reload_user_files`] replaces it wholesale when the file is edited.
fn ignore_list() -> &'static Mutex<HashSet<String>> {
    static LIST: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    LIST.get_or_init(|| Mutex::new(parse_ignore_list(&read_user_file("ignore.txt"))))
}

/// Parse the ignore file: one word per line, `#` starting a comment, folded to
/// lowercase to match the (lowercase) reading of the key buffer.
fn parse_ignore_list(text: &str) -> std::collections::HashSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_lowercase)
        .collect()
}

/// The abbreviation table, read on first use and again whenever the file
/// changes. A missing or unreadable file simply means "no abbreviations" — this
/// is an optional convenience, not something worth failing startup or nagging
/// about.
fn abbreviations() -> &'static Mutex<HashMap<String, String>> {
    static TABLE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(parse_abbreviations(&read_user_file("abbrev.txt"))))
}

/// The text of one of the user's list files, or empty if it isn't there.
fn read_user_file(name: &str) -> String {
    user_path(name)
        .and_then(|p| crate::settings::read_user_text(&p).ok())
        .unwrap_or_default()
}

// Serialize file reads and editor saves so an older reload cannot publish
// over a newer edit. Typing only needs the individual live tables.
static RULE_EDITS: Mutex<()> = Mutex::new(());

fn replace_rules<T>(live: &Mutex<T>, mut next: T) {
    // Drop the old table after releasing the lookup lock.
    std::mem::swap(&mut *crate::types::lock_forgiving(live), &mut next);
}

/// Automatic reloads have no settings window in which to report errors.
pub fn reload_user_files() {
    if let Err(error) = try_reload_user_files() {
        eprintln!("{error}");
    }
}

/// Reload each readable list, keeping the previous rules for failed reads.
/// The session's undo list is independent of edits to these files.
pub fn try_reload_user_files() -> Result<(), String> {
    let dir = config_dir().ok_or("No configuration directory")?;
    reload_rules(|name| crate::settings::read_optional_user_text(&dir.join(name)))
}

fn reload_rules(read: impl Fn(&str) -> std::io::Result<Option<String>>) -> Result<(), String> {
    let _edit = crate::types::lock_forgiving(&RULE_EDITS);
    let mut failures = Vec::new();
    for kind in RuleKind::ALL {
        let name = kind.file();
        let text = match read(name) {
            Ok(text) => text.unwrap_or_default(),
            Err(error) => {
                failures.push((name, error));
                continue;
            }
        };
        match kind {
            RuleKind::Phrases => match phrases::parse(&text) {
                Ok(index) => replace_rules(phrases::live(), index),
                Err(error) => failures.push((
                    name,
                    std::io::Error::new(std::io::ErrorKind::InvalidData, error),
                )),
            },
            RuleKind::Abbreviations => {
                replace_rules(abbreviations(), parse_abbreviations(&text));
            }
            RuleKind::Ignored => {
                replace_rules(ignore_list(), parse_ignore_list(&text));
            }
            RuleKind::Learned => {
                replace_rules(learned_words(), parse_learned(&text));
            }
        }
    }
    match failures.as_slice() {
        [] => Ok(()),
        [(name, error)] => Err(format!(
            "Kept previous rules for {name}. Read failed: {error}"
        )),
        _ => {
            // Keep all affected names visible even in a narrow status line.
            for (name, error) in &failures {
                eprintln!("Could not reload {name}: {error}");
            }
            let names = failures
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>();
            Err(format!(
                "Read failed. Kept previous rules for {}.",
                names.join(", ")
            ))
        }
    }
}

/// Change one ignored word using the editor's atomic save and conflict checks.
/// Live rules change only after persistence succeeds; unrelated lines survive.
pub fn set_word_ignored(word: &str, ignored: bool) -> Result<(), String> {
    let word = word.trim().to_lowercase();
    if word.is_empty()
        || word.starts_with('#')
        || word.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Choose a single word without spaces to change its ignored status.".into());
    }
    let mut editor = RuleEditor::open(RuleKind::Ignored)?;
    if ignored {
        if !parse_ignore_list(&editor.text).contains(&word) {
            editor.text.push_str(&appended_line(&editor.text, &word));
        }
    } else {
        editor.text = editor
            .text
            .split_inclusive('\n')
            .filter(|line| line.trim().to_lowercase() != word)
            .collect();
    }
    editor.save()
}

/// What to append to `existing` to list `word`.
///
/// A file whose last line has no newline of its own would otherwise gain a
/// line reading `previouswordnewword`, listing neither — and the user's last
/// entry would stop working, which is a strange thing to have happen from
/// clicking a menu item about a different word.
///
fn appended_line(existing: &str, word: &str) -> String {
    let newline = crate::settings::line_ending(existing);
    let lead = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        newline
    };
    format!("{lead}{word}{newline}")
}

/// How many abbreviations and ignored words are loaded — what `--status`
/// reports, so a user who has just edited a file can see it took.
pub fn list_counts() -> (usize, usize, usize) {
    (
        abbreviations().lock().map(|t| t.len()).unwrap_or(0),
        ignore_list().lock().map(|l| l.len()).unwrap_or(0),
        // Only the words that have actually crossed the threshold: a single
        // undo is in the file but is not yet doing anything, and reporting it
        // as a retired word would be a lie about why a correction still fires.
        learned_words()
            .lock()
            .map(|c| c.values().filter(|n| **n >= LEARNED_MIN).count())
            .unwrap_or(0),
    )
}

/// How often the user's list files are checked for edits, where they have to be
/// checked at all. Slow enough to be cheap, fast enough that
/// adding an abbreviation and typing it feels like the same action.
const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// The files this watches, and the only ones the user is meant to edit.
const WATCHED: [&str; 4] = ["phrases.txt", "abbrev.txt", "ignore.txt", LEARNED_FILE];

/// Watch user word rule files and reload them in place.
///
/// Reading these once at startup made the files a restart away from taking
/// effect, which for `abbrev.txt` is most of the cost of using it at all: an
/// abbreviation is written *because* you are about to type it.
///
/// Linux uses inotify and macOS uses kqueue. Polling covers Windows,
/// linked paths and native watch failures.
pub fn spawn_watcher() {
    // Named so that a stray thread in `top -H` or a debugger identifies itself
    // instead of showing up as another anonymous copy of the process name.
    let spawned = std::thread::Builder::new()
        .name("recast-watch".into())
        .spawn(watch_forever);
    // A thread that cannot be created is not worth failing startup over: the
    // lists still load once at startup and the tray's "Reload lists" still
    // works. Only the automatic pickup is lost.
    if spawned.is_err() {
        eprintln!(
            "Could not start the list watcher. Reload lists to apply changes to word rule files."
        );
    }
}

/// Block until one of the watched files changes, reload, repeat.
#[cfg(target_os = "linux")]
fn watch_forever() {
    use nix::sys::inotify::{InitFlags, Inotify};

    // The *directory*, not the two files. Editors overwhelmingly save by
    // writing a temporary file and renaming it over the target, which replaces
    // the inode — a watch on the file itself would survive exactly one save and
    // then be watching something that no longer has a name.
    let Some(dir) = config_dir() else {
        return poll_watch();
    };
    // It may not exist yet: the user has never written either file. Creating it
    // is reasonable here — it is our own directory, and the alternative is
    // watching nothing until a restart that happens to come after they save.
    if std::fs::create_dir_all(&dir).is_err() || watch_crosses_symlink(&dir) {
        return poll_watch();
    }

    let Ok(inotify) = Inotify::init(InitFlags::empty()) else {
        return poll_watch();
    };
    if inotify.add_watch(&dir, watch_flags()).is_err() {
        drop(inotify);
        return poll_watch();
    }

    // Edits to a symlink target outside this directory generate no events here.
    let linked_rules = || {
        WATCHED.iter().any(|name| {
            std::fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.file_type().is_symlink())
        })
    };
    // Apply edits made after the tables were loaded but before registration.
    reload_user_files();
    while !linked_rules() {
        match watch_once(&inotify) {
            Ok(WatchEvent::Reload) => reload_user_files(),
            Ok(WatchEvent::Unrelated) => {}
            // A moved watch still follows the old inode.
            Ok(WatchEvent::Lost) | Err(_) => break,
        }
    }
    drop(inotify);
    poll_watch();
}

#[cfg(unix)]
fn watch_crosses_symlink(dir: &std::path::Path) -> bool {
    // A watch on the resolved directory stays on the old target if a link changes.
    dir.ancestors()
        .any(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink()))
}

#[cfg(target_os = "linux")]
fn watch_flags() -> nix::sys::inotify::AddWatchFlags {
    use nix::sys::inotify::AddWatchFlags as Flags;
    // Track both ordinary file saves and loss of the directory's pathname.
    Flags::IN_CLOSE_WRITE
        // Restoring read permission can make a previously failed reload succeed.
        | Flags::IN_ATTRIB
        | Flags::IN_MOVED_FROM
        | Flags::IN_MOVED_TO
        | Flags::IN_CREATE
        | Flags::IN_DELETE
        | Flags::IN_DELETE_SELF
        | Flags::IN_MOVE_SELF
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
enum WatchEvent {
    Unrelated,
    Reload,
    Lost,
}

#[cfg(target_os = "linux")]
fn watch_once(inotify: &nix::sys::inotify::Inotify) -> nix::Result<WatchEvent> {
    use nix::sys::inotify::AddWatchFlags as Flags;
    let events = inotify.read_events()?;
    let lost = Flags::IN_IGNORED | Flags::IN_DELETE_SELF | Flags::IN_MOVE_SELF | Flags::IN_UNMOUNT;
    if events.iter().any(|event| event.mask.intersects(lost)) {
        return Ok(WatchEvent::Lost);
    }
    let changed = events.iter().any(|event| {
        event.mask.contains(Flags::IN_Q_OVERFLOW)
            || event
                .name
                .as_ref()
                .and_then(|name| name.to_str())
                .is_some_and(|name| WATCHED.contains(&name))
    });
    Ok(if changed {
        WatchEvent::Reload
    } else {
        WatchEvent::Unrelated
    })
}

#[cfg(target_os = "macos")]
mod macos_watch;

#[cfg(not(target_os = "linux"))]
fn watch_forever() {
    #[cfg(target_os = "macos")]
    if let Some(dir) = config_dir() {
        let _ = macos_watch::run(&dir);
    }
    poll_watch()
}

fn poll_watch() {
    let mut last = poll_once(None);
    loop {
        std::thread::sleep(WATCH_INTERVAL);
        last = poll_once(Some(last));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<std::time::SystemTime>,
    size: u64,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}

type FileStamps = [Option<FileStamp>; WATCHED.len()];

fn poll_once(last: Option<FileStamps>) -> FileStamps {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let now = WATCHED.map(|name| {
        user_path(name)
            // A dangling link is a read error, so we retain its old rules.
            // Removing that link is a deletion and must produce a new stamp.
            .and_then(|path| {
                std::fs::metadata(&path)
                    .or_else(|_| std::fs::symlink_metadata(path))
                    .ok()
            })
            .map(|metadata| FileStamp {
                modified: metadata.modified().ok(),
                size: metadata.len(),
                // Atomic saves may preserve timestamps and file size.
                #[cfg(unix)]
                identity: (metadata.dev(), metadata.ino()),
                #[cfg(unix)]
                changed: (metadata.ctime(), metadata.ctime_nsec()),
            })
    });
    // Capture the baseline before reloading, so an edit during that reload
    // remains visible on the next poll. Always reload when taking over a lost
    // watch: its replacement directory may already contain the user's edits.
    if last != Some(now) {
        reload_user_files();
    }
    now
}

/// Parse the abbreviation file: one `abbreviation = expansion` per line, `=` or
/// a tab as the separator, `#` starting a comment line. Keys are lowercased
/// (the buffer only ever holds lowercase readings) and blank or malformed lines
/// are skipped rather than rejected — a typo in the file should cost the user
/// that one line, not the whole table.
fn parse_abbreviations(text: &str) -> HashMap<String, String> {
    let mut table = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Ok((key, value)) = abbreviation_parts(line) {
            table.insert(key.to_lowercase(), value.to_string());
        }
    }
    table
}

fn abbreviation_parts(line: &str) -> Result<(&str, &str), &'static str> {
    // A tab after a single token can delimit keys containing a literal '='.
    let (key, value) = line
        .split_once('\t')
        .filter(|(key, _)| !key.trim().contains(char::is_whitespace))
        .or_else(|| line.split_once('='))
        .ok_or("use shortcut = expansion")?;
    let (key, value) = (key.trim(), value.trim());
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("enter one word without spaces");
    }
    // Tabs inside expansions are literal. Other controls and Unicode line
    // breaks cannot be replayed as one line of text.
    if value.is_empty()
        || value
            .chars()
            .any(|c| (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err("enter a single-line expansion");
    }
    Ok((key, value))
}

#[cfg(test)]
mod learned_list {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn learned_saves_preserve_unrelated_symlink_targets() {
        const CHILD: &str = "RECAST_LEARNED_SYMLINK_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "complete::learned_list::learned_saves_preserve_unrelated_symlink_targets",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let dir = config_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LEARNED_FILE);
        let unrelated = dir.join("unrelated.txt");
        std::fs::write(&unrelated, "keep this file\n").unwrap();
        let old_temp = path.with_extension("txt.tmp");
        std::os::unix::fs::symlink(&unrelated, &old_temp).unwrap();
        let counts = HashMap::from([("example".into(), 2)]);
        write_learned(&counts);
        assert_eq!(
            std::fs::read_to_string(&unrelated).unwrap(),
            "keep this file\n"
        );
        assert!(std::fs::symlink_metadata(&old_temp)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            parse_learned(&std::fs::read_to_string(&path).unwrap()),
            counts
        );

        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&unrelated, &path).unwrap();
        write_learned(&counts);
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(&unrelated).unwrap(),
            "keep this file\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn learning_preserves_a_maximum_count_from_the_user_file() {
        const CHILD: &str = "RECAST_LEARNED_MAX_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "complete::learned_list::learning_preserves_a_maximum_count_from_the_user_file",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let dir = config_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LEARNED_FILE);
        std::fs::write(&path, format!("example\t{}\n", u32::MAX)).unwrap();
        assert!(learned("example"));
        suppress("example");
        seed_legacy_undo("example");
        assert!(learned("example"));
        assert_eq!(
            parse_learned(&std::fs::read_to_string(&path).unwrap())["example"],
            u32::MAX
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_count_survives_being_written_and_read_back() {
        let mut counts = HashMap::new();
        counts.insert("supino".to_string(), 3);
        counts.insert("recast".to_string(), 1);
        assert_eq!(parse_learned(&learned_text(&counts)), counts);
    }

    #[test]
    fn the_file_is_editable_by_hand() {
        // Comments and blanks are skipped, and a bare word with no count is
        // read as one undo — "just put the word in" has to work, because that
        // is what a user editing this file will do.
        let counts = parse_learned(
            "# mine\n\
             \n\
             supino\t4\n\
             ori\n\
             Github\t2\n\
             \tnonsense\n",
        );
        assert_eq!(counts.get("supino"), Some(&4));
        assert_eq!(counts.get("ori"), Some(&1), "a bare word counts once");
        assert_eq!(counts.get("github"), Some(&2), "folded like every reading");
        assert_eq!(counts.get("#"), None);
        assert_eq!(counts.len(), 4, "the empty word is not an entry");
    }

    #[test]
    fn legacy_counts_retain_their_original_threshold() {
        // Existing count files retain their interpretation for compatibility.
        // New undo gestures never update these counts.
        let mut counts = HashMap::new();
        counts.insert("sami".to_string(), 1);
        assert!(
            counts["sami"] < LEARNED_MIN,
            "legacy count one is below the saved threshold"
        );
        counts.insert("sami".to_string(), 2);
        assert!(counts["sami"] >= LEARNED_MIN);
    }

    #[test]
    fn the_file_leads_with_what_is_most_disagreed_with() {
        let mut counts = HashMap::new();
        counts.insert("once".to_string(), 1);
        counts.insert("often".to_string(), 9);
        counts.insert("twice".to_string(), 2);
        let text = learned_text(&counts);
        let listed: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split('\t').next())
            .collect();
        assert_eq!(listed, ["often", "twice", "once"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(words: &[&str]) -> Dict {
        Dict::of(words)
    }

    fn freq(entries: &[(&str, u32)]) -> Freq {
        Freq::of(entries)
    }

    /// Every candidate, in offer order, under the shipped defaults
    /// (`Config::from_env`).
    fn offers(prefix: &str, d: Dict, f: Freq) -> Vec<String> {
        completions_with(
            prefix,
            d,
            f,
            crate::config::DEFAULT_COMPLETE_MIN_LEN,
            crate::config::DEFAULT_COMPLETE_MAX_RANK,
        )
    }

    /// What the first tap of the completion key puts on screen.
    fn finish(prefix: &str, d: Dict, f: Freq) -> Option<String> {
        offers(prefix, d, f).into_iter().next()
    }

    #[test]
    fn filtering_saved_words_preserves_every_offer() {
        let words = [
            "xompany",
            "cxmpany",
            "xcompany",
            "ocmpany",
            "company",
            "ompany",
            "compuserve",
            "completions",
            "coxxletion",
            "aaitem676",
            "o'connor",
            "doctor's",
            "מחשבונים",
            "למחשבים",
            "צה״לית",
            "צה\"לית",
            "ומחשבונים",
            "קודקודים",
            "חדרים",
            "unrelated",
        ]
        .map(str::to_owned);
        for prefix in [
            "com",
            "comp",
            "comple",
            "compuser",
            "aaitem6",
            "doctor'",
            "o'c",
            "למחש",
            "ולמחש",
            "ובמחש",
            "צה״ל",
            "צה\"ל",
            "קוד",
            "חדר",
        ] {
            let relevant = saved_filter(prefix);
            let filtered: Vec<_> = words
                .iter()
                .filter(|word| relevant(word))
                .cloned()
                .collect();
            assert!(filtered.len() < words.len());
            let offers = |saved: &[String]| {
                completions_from(
                    prefix,
                    dict(&[]),
                    freq(&[]),
                    3,
                    20_000,
                    saved,
                    Ranking {
                        all: true,
                        ..Default::default()
                    },
                )
            };
            assert_eq!(offers(&filtered), offers(&words), "{prefix}");
        }
    }

    #[test]
    fn saved_identifiers_remain_reachable_after_punctuation_and_digits() {
        let saved =
            ["sha256sum", "my_tool", "node.js", "tool-name", "אבוריג׳יני"].map(str::to_owned);
        for (prefix, expected) in [
            ("sha2", "sha256sum"),
            ("my_", "my_tool"),
            ("node.", "node.js"),
            ("tool-", "tool-name"),
            ("אבור", "אבוריג׳יני"),
        ] {
            let offers = completions_from(
                prefix,
                Dict::new(""),
                Freq::EMPTY,
                2,
                0,
                &saved,
                Ranking {
                    all: true,
                    ..Ranking::default()
                },
            );
            assert_eq!(offers, [expected], "{prefix}");
        }
    }

    #[test]
    fn common_short_completions_keep_their_frequency_weight() {
        let d = dict(&["hello", "help", "helmet"]);
        let f = freq(&[("hello", 500), ("help", 140), ("helmet", 9_000)]);
        assert_eq!(finish("hel", d, f).as_deref(), Some("help"));
        assert_eq!(offers("hel", d, f), ["help", "hello", "helmet"]);
    }

    #[test]
    fn completion_rejects_empty_prefixes_and_overlong_apostrophe_forms() {
        let stem = "a".repeat(crate::types::MAX_WORD_KEYS - 2);
        let folded = format!("{stem}ll");
        let d = dict(&[&stem, &folded, "i", "ill"]);
        let f = freq(&[(&folded, 0), (&stem, 1), ("ill", 2)]);
        let all = |prefix: &str| {
            completions_from(
                prefix,
                d,
                f,
                0,
                100_000,
                &[],
                Ranking {
                    all: true,
                    ..Ranking::default()
                },
            )
        };
        assert!(all("").is_empty());
        let offers = all(&format!("{stem}'"));
        assert!(offers
            .iter()
            .all(|word| word.len() <= crate::types::MAX_WORD_KEYS));
        assert!(offers.contains(&format!("{stem}'s")));
        assert!(!all("i'").contains(&"i's".to_owned()));
    }

    #[test]
    fn full_pool_completes_rare_possessives_and_hebrew_quotes() {
        let d = dict(&["quizzical", "ג'ירפה", "צה\"ל"]);
        for (prefix, expected) in [
            ("quizzical'", "quizzical's"),
            ("ג'י", "ג'ירפה"),
            ("ג׳י", "ג׳ירפה"),
            ("צה\"", "צה\"ל"),
            ("צה״", "צה״ל"),
        ] {
            let all = completions_from(
                prefix,
                d,
                Freq::EMPTY,
                2,
                0,
                &[],
                Ranking {
                    all: true,
                    ..Ranking::default()
                },
            );
            assert!(all.iter().any(|word| word == expected), "{prefix}: {all:?}");
        }
        let mixed_quotes = dict(&["ג'ו'נסון"]);
        assert_eq!(
            completions_from(
                "ג'ו׳נ",
                mixed_quotes,
                Freq::EMPTY,
                2,
                0,
                &[],
                Ranking {
                    all: true,
                    ..Ranking::default()
                },
            ),
            ["ג'ו׳נסון"]
        );
    }

    #[test]
    fn full_pool_keeps_saved_possessives_out_of_dictionary_fallback() {
        let d = dict(&["doctor"]);
        let f = freq(&[("doctors", 6_000), ("doctor's-office", 20_000)]);
        let saved = ["doctor's", "doctor's-office"].map(str::to_owned);
        for all in [false, true] {
            assert_eq!(
                completions_from(
                    "doctor'",
                    d,
                    f,
                    2,
                    5_000,
                    &saved,
                    Ranking {
                        all,
                        ..Ranking::default()
                    },
                ),
                ["doctor's", "doctor's-office"]
            );
        }
    }

    #[test]
    fn apostrophe_completion_uses_canonical_forms_and_frequency_evidence() {
        let d = dict(&[
            "do", "dont", "you", "youre", "keyboard", "i", "im", "ill", "could",
        ]);
        let f = freq(&[
            ("dont", 10),
            ("youre", 20),
            ("keyboard", 30),
            ("im", 40),
            ("ill", 50),
            ("could", 60),
        ]);
        for (prefix, expected) in [
            ("don'", "don't"),
            ("you'r", "you're"),
            ("keyboard'", "keyboard's"),
        ] {
            assert_eq!(finish(prefix, d, f).as_deref(), Some(expected), "{prefix}");
        }
        assert_eq!(completions_with("i'", d, f, 2, 30_000), ["i'm", "i'll"]);
        assert!(offers("could'v", d, f).contains(&"could've".to_owned()));
        assert!(offers(
            "could'v",
            crate::dictionary::en_dict(),
            crate::dictionary::en_freq()
        )
        .contains(&"could've".to_owned()));
        for prefix in [
            "don't",
            "don''",
            "don'zz",
            "don_1'",
            "http://don'",
            "keyb'oard",
            "שלום'",
        ] {
            assert!(offers(prefix, d, f).is_empty(), "{prefix}");
        }
        assert!(offers("don'", d, Freq::EMPTY).is_empty());
        assert!(offers("unknown'", d, f).is_empty());
        assert!(completions_with("don'", d, f, 3, 5).is_empty());
    }

    #[test]
    fn saved_apostrophe_identifiers_remain_reachable_after_digits_and_punctuation() {
        let saved = [
            "o'co1",
            "o'con_nor",
            "o'co/nor",
            "user2'name3",
            "o'connor's",
            "o'connors'",
            "rock'n'roll",
        ]
        .map(str::to_owned);
        for (prefix, expected) in [
            ("o'co", "o'co1"),
            ("o'con_", "o'con_nor"),
            ("o'co/", "o'co/nor"),
            ("user2'na", "user2'name3"),
            ("o'conn", "o'connor's"),
            ("o'connor'", "o'connor's"),
            ("o'connors", "o'connors'"),
            ("rock'n'r", "rock'n'roll"),
        ] {
            let offers = completions_from(
                prefix,
                Dict::new(""),
                Freq::EMPTY,
                2,
                0,
                &saved,
                Ranking {
                    all: true,
                    ..Ranking::default()
                },
            );
            assert!(
                offers.contains(&expected.to_owned()),
                "{prefix}: {offers:?}"
            );
        }
    }

    #[test]
    fn apostrophe_completion_preserves_saved_names_and_deduplicates_forms() {
        let saved = [
            "o'connor",
            "o'connor",
            "o'conel",
            "o'cooper",
            "o'corin",
            "o'cove",
            "o''connor",
            "o'co nor",
            "o'coשלום",
        ]
        .map(str::to_owned);
        let names = completions_from(
            "o'co",
            Dict::of(&[]),
            Freq::EMPTY,
            3,
            30_000,
            &saved,
            Ranking::default(),
        );
        assert_eq!(names.first().map(String::as_str), Some("o'connor"));
        assert_eq!(names.len(), MAX_CANDIDATES);
        assert!(names.iter().all(|word| !word.contains("''")
            && word.bytes().all(|c| c.is_ascii_lowercase() || c == b'\'')));
        assert_eq!(names.iter().filter(|word| *word == "o'connor").count(), 1);
        let d = dict(&["dont"]);
        let f = freq(&[("dont", 10)]);
        assert_eq!(
            completions_from(
                "don'",
                d,
                f,
                3,
                30_000,
                &["don't".into()],
                Ranking::default()
            ),
            ["don't"]
        );
    }

    #[test]
    fn saved_apostrophe_name_completion_preserves_typed_capitalization() {
        let inserted = ignore_list().lock().unwrap().insert("o'connor".into());
        let offers = [
            ("O'co", "O'connor"),
            ("O'Co", "O'Connor"),
            ("o'Co", "o'Connor"),
        ]
        .map(|(typed, expected)| {
            let keys: Vec<_> = typed
                .chars()
                .map(|c| (c.to_ascii_lowercase(), c.is_ascii_uppercase()))
                .collect();
            let offers = crate::dictionary::complete_candidates(
                &keys,
                |key| Some(key.0),
                |key| key.1,
                crate::dictionary::en_dict(),
                Some(crate::types::Language::English),
                None,
            );
            (expected, offers)
        });
        if inserted {
            ignore_list().lock().unwrap().remove("o'connor");
        }
        for (expected, offers) in offers {
            assert!(offers.iter().any(|word| word == expected), "{offers:?}");
        }
    }

    #[test]
    fn long_suffixes_have_a_bounded_benefit() {
        let d = dict(&["compute", "computer", "computationally"]);
        let f = freq(&[("compute", 100), ("computer", 80), ("computationally", 250)]);
        assert_eq!(
            offers("comp", d, f),
            ["computer", "compute", "computationally"]
        );
        let d = dict(&["abcdefgh", "abcdefghijklmnop"]);
        let f = freq(&[("abcdefgh", 100), ("abcdefghijklmnop", 100)]);
        assert_eq!(finish("abc", d, f).as_deref(), Some("abcdefgh"));
    }

    #[test]
    fn completion_handles_hebrew_saved_words_and_single_prefix_typos() {
        let d = dict(&["keyboard", "keynote"]);
        let f = freq(&[("keyboard", 100), ("keynote", 500)]);
        for prefix in ["keyb", "keyba", "keybo", "keyob", "keyxb", "kexb"] {
            assert_eq!(
                finish(prefix, d, f).as_deref(),
                Some("keyboard"),
                "{prefix}"
            );
        }
        assert_eq!(finish("key", d, f).as_deref(), Some("keyboard"));
        assert!(
            offers("kxxb", d, f).is_empty(),
            "two edits must not be offered"
        );
        let hebrew = dict(&["שלום", "שלומות"]);
        let ranks = freq(&[("שלום", 100), ("שלומות", 500)]);
        assert!(completions_with("של", hebrew, ranks, 3, 30_000).is_empty());
        assert_eq!(finish("שלו", hebrew, ranks).as_deref(), Some("שלום"));
        assert_eq!(finish("שול", hebrew, ranks).as_deref(), Some("שלום"));
        let saved = [
            "supino",
            "api_v2",
            "node.js",
            "supino",
            "supino name",
            "supinoשלום",
        ]
        .map(str::to_owned);
        assert_eq!(
            completions_from(
                "sup",
                Dict::of(&[]),
                Freq::EMPTY,
                3,
                30_000,
                &saved,
                Ranking::default()
            ),
            ["supino"]
        );
        assert_eq!(
            completions_from(
                "api",
                Dict::of(&[]),
                Freq::EMPTY,
                3,
                30_000,
                &saved,
                Ranking::default()
            ),
            ["api_v2"]
        );
        assert_eq!(
            completions_from(
                "nod",
                Dict::of(&[]),
                Freq::EMPTY,
                3,
                30_000,
                &saved,
                Ranking::default()
            ),
            ["node.js"]
        );
        // Strong exact offers still lead penalized approximate matches.
        assert_eq!(
            offers("keyb", d, f).first().map(String::as_str),
            Some("keyboard")
        );
        let d = dict(&["baked", "based"]);
        let f = freq(&[("baked", 100), ("based", 100)]);
        for _ in 0..10 {
            assert_eq!(offers("baxed", d, f), Vec::<String>::new());
            assert_eq!(offers("bax", d, f), ["baked", "based"]);
        }
    }

    #[test]
    fn bundled_phrases_work_without_learning_in_both_languages() {
        let mut context = PhraseContext::default();
        context.observe("good", false);
        assert_eq!(context.boost("morning"), 4.0);
        assert_eq!(context.boost("mourning"), 1.0);
        context.observe("תודה", false);
        assert_eq!(context.boost("רבה"), 4.0);
        assert!(context.pairs.is_empty());
        context.clear();
        assert_eq!(context.boost("רבה"), 1.0);
        let mut seen = HashSet::new();
        for line in include_str!("phrases.tsv")
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), 3);
            assert!(seen.insert((fields[0], fields[1])));
            assert!((1.0..=4.0).contains(&fields[2].parse::<f64>().unwrap()));
            assert!(fields[..2]
                .iter()
                .all(|word| !word.is_empty() && word.chars().all(char::is_alphabetic)));
        }
    }

    #[test]
    fn longer_context_changes_completion_and_reset_discards_it() {
        // Synthetic measured-count fixture, independent of corpus frequencies.
        let model = "at\t100\t1000\nat the\t100\t100\nat the bank\t12\t100\nband\t20\t1000\nbank\t20\t1000\njoined\t100\t1000\njoined the\t100\t100\njoined the band\t12\t100\nthe\t100\t1000\nthe band\t12\t100\nthe bank\t12\t100\n";
        let mut context = PhraseContext::with_model(model);
        let d = dict(&["bank", "band"]);
        // Equal unigram ranks isolate the evidence added by longer history.
        let f = freq(&[("bank", 100), ("band", 100)]);
        let offers = |context: &PhraseContext| completions_in_context("ban", d, f, Some(context));
        for word in ["at", "the"] {
            context.observe(word, false);
        }
        assert_eq!(offers(&context)[0], "bank");
        context.clear();
        for word in ["joined", "the"] {
            context.observe(word, false);
        }
        assert_eq!(offers(&context)[0], "band");
        context.observe("sentence.", false);
        assert_eq!(context.boost("bank"), 1.0);
        assert_eq!(offers(&context)[0], "band");
        assert!(
            context.pairs.is_empty(),
            "public context needs no personal learning"
        );
    }

    #[test]
    fn additional_measured_pairs_rank_explicit_offers_without_changing_automatic_spelling() {
        // "worry about" is measured eight times but falls outside the capped
        // public phrase list. Equal edit costs isolate its new ranking evidence.
        let d = dict(&["above", "about"]);
        let f = freq(&[("above", 100), ("about", 180)]);
        let mut context = PhraseContext::default();
        context.observe("worry", false);
        assert_eq!(phrase_boost("worry", "about"), 1.0);
        assert_eq!(context.boost("about"), 1.0);
        assert_eq!(context.offer_boost("about"), 4.0);
        assert_eq!(completions_in_context("abo", d, f, None)[0], "above");
        assert_eq!(
            completions_in_context("abo", d, f, Some(&context))[0],
            "about"
        );
        assert_eq!(
            crate::spell::correction_suggestions("abovt", d, f, None)[0],
            "above"
        );
        assert_eq!(
            crate::spell::correction_suggestions("abovt", d, f, Some(&context))[0],
            "about"
        );
        assert_eq!(
            crate::spell::suggestions("abovt", d, f, Some(&context))[0],
            "about"
        );
        let automatic = crate::spell::assess("abovt", d, f, None);
        let contextual = crate::spell::assess("abovt", d, f, Some(&context));
        assert_eq!(automatic.correction, contextual.correction);
        assert_eq!(automatic.lead, contextual.lead);
        let original = automatic.best.unwrap();
        let unchanged = contextual.best.unwrap();
        assert_eq!(original.text, unchanged.text);
        assert_eq!(original.score, unchanged.score);
        assert!(context.pairs.is_empty());

        context.observe("שלום", false);
        assert_eq!(context.offer_boost("about"), 1.0);
        context.observe("worry", false);
        assert_eq!(context.offer_boost("about"), 4.0);
        context.observe("word.", false);
        assert_eq!(context.offer_boost("about"), 1.0);
        context.observe("worry", false);
        context.clear();
        assert_eq!(context.offer_boost("about"), 1.0);
        assert_eq!(
            completions_in_context("abo", d, f, Some(&context))[0],
            "above"
        );
    }

    #[test]
    fn newly_covered_pair_changes_completion_with_embedded_word_lists() {
        let mut context = PhraseContext::default();
        context.observe("task", false);
        let dictionary = crate::dictionary::en_dict();
        let frequency = crate::dictionary::en_freq();
        assert_eq!(phrase_boost("task", "force"), 1.0);
        assert_eq!(
            completions_in_context("for", dictionary, frequency, None)[0],
            "forget"
        );
        assert_eq!(
            completions_in_context("for", dictionary, frequency, Some(&context))[0],
            "force"
        );
        assert_eq!(context.automatic_discount("force"), 0.0);
        assert!(context.pairs.is_empty());
    }

    #[test]
    fn offer_priors_combine_overlaps_once_and_preserve_longer_history() {
        let mut context = PhraseContext::default();
        for _ in 0..4 {
            context.observe("good", true);
            context.observe("morning", true);
        }
        context.observe("good", true);
        assert_eq!(context.offer_boost("morning"), 4.0);
        context.clear();
        for _ in 0..4 {
            context.observe("worry", true);
            context.observe("about", true);
        }
        context.observe("worry", true);
        assert_eq!(context.boost("about"), 3.0);
        assert_eq!(context.offer_boost("about"), 4.0);
        context.forget_learning();
        assert_eq!(context.boost("about"), 1.0);
        assert_eq!(context.offer_boost("about"), 4.0);

        let model = "about\t20\t1000\nnever\t100\t1000\nnever worry\t100\t100\nnever worry about\t12\t100\nworry\t100\t1000\nworry about\t12\t100\n";
        let mut context = PhraseContext::with_model(model);
        for word in ["never", "worry"] {
            context.observe(word, false);
        }
        assert!(context.boost("about") > 1.0);
        assert_eq!(context.offer_boost("about"), 4.0 * context.boost("about"));
        assert!(context.pairs.is_empty());
    }

    #[test]
    fn measured_phrases_are_attested_bounded_and_work_without_learning() {
        let mut seen = HashSet::new();
        for line in include_str!("phrase_counts.tsv")
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), 6);
            assert!(seen.insert((fields[0], fields[1])));
            let weight = fields[2].parse::<f64>().unwrap();
            let count = fields[3].parse::<u32>().unwrap();
            let previous = fields[4].parse::<u32>().unwrap();
            let next = fields[5].parse::<u32>().unwrap();
            assert!((2.0..=4.0).contains(&weight));
            assert!(count >= 5 && count <= previous && count <= next);
            assert!(count as f64 / previous as f64 >= 0.05);
            assert!(fields[..2]
                .iter()
                .all(|word| (2..=20).contains(&word.chars().count())
                    && (word.chars().all(|c| c.is_ascii_lowercase())
                        || word.chars().all(|c| ('א'..='ת').contains(&c)))));
        }
        assert!(seen.len() > 500);
        let mut context = PhraseContext::default();
        context.observe("prime", false);
        assert_eq!(context.boost("minister"), 4.0);
        let dict = dict(&["minimal", "minister"]);
        let freq = freq(&[("minimal", 100), ("minister", 180)]);
        assert_eq!(
            completions_in_context("min", dict, freq, None)[0],
            "minimal"
        );
        assert_eq!(
            completions_in_context("min", dict, freq, Some(&context))[0],
            "minister"
        );
        context.observe("ראש", false);
        assert_eq!(context.boost("הממשלה"), 4.0);
        assert!(context.pairs.is_empty());
        context.clear();
        assert_eq!(context.boost("הממשלה"), 1.0);
    }

    #[test]
    fn saved_words_keep_priority_without_hiding_typo_recovery() {
        let d = dict(&["keyboard", "keybinding"]);
        let f = freq(&[("keyboard", 2_000), ("keybinding", 45_000)]);
        let saved = ["keybinding".to_owned(), "keyvintage".to_owned()];
        let choices =
            |prefix| completions_from(prefix, d, f, 2, 30_000, &saved, Ranking::default());
        assert_eq!(choices("keyb")[0], "keybinding");
        assert!(choices("keyv").iter().any(|word| word == "keyboard"));
        for prefix in ["keyib", "keyxbi", "kybi", "keybinx"] {
            assert!(
                choices(prefix).iter().any(|word| word == "keybinding"),
                "{prefix}"
            );
        }
    }

    #[test]
    fn strong_typo_matches_compete_with_weak_exact_matches() {
        let d = dict(&["keyvine", "keyboard"]);
        let f = freq(&[("keyvine", 10_000), ("keyboard", 100)]);
        assert_eq!(offers("keyv", d, f), ["keyboard", "keyvine"]);
        let f = freq(&[("keyvine", 100), ("keyboard", 100)]);
        assert_eq!(
            offers("keyv", d, f).first().map(String::as_str),
            Some("keyvine")
        );
    }

    #[test]
    fn later_slots_account_for_all_cycle_taps() {
        let d = dict(&["abcde", "abcdefg", "abcdefghijk"]);
        let f = freq(&[("abcde", 10), ("abcdefg", 40), ("abcdefghijk", 100)]);
        assert_eq!(offers("abc", d, f), ["abcde", "abcdefg", "abcdefghijk"]);
    }

    #[test]
    fn repeated_phrase_evidence_breaks_completion_ambiguity() {
        let d = dict(&["keyboard", "keyboards"]);
        let f = freq(&[("keyboard", 100), ("keyboards", 180)]);
        let mut context = PhraseContext::default();
        let choices = |context: &PhraseContext| {
            completions_from(
                "keyb",
                d,
                f,
                3,
                30_000,
                &[],
                Ranking {
                    context: Some(context),
                    ..Ranking::default()
                },
            )
        };
        for word in ["my", "keyboards", "my"] {
            context.retain(word);
        }
        assert_eq!(
            choices(&context)[0],
            "keyboard",
            "one observation is insufficient"
        );
        for word in ["keyboards", "my"] {
            context.retain(word);
        }
        assert_eq!(choices(&context)[0], "keyboards");
        context.retain("period.");
        assert_eq!(
            choices(&context)[0],
            "keyboard",
            "punctuation ends the phrase"
        );
        context.retain("my");
        context.clear();
        context.retain("my");
        assert_eq!(
            choices(&context)[0],
            "keyboard",
            "reset forgets pair counts too"
        );
        for word in ["שלום", "עולם", "שלום", "עולם", "שלום"] {
            context.retain(word);
        }
        assert_eq!(context.boost("עולם"), 2.0);
    }

    #[test]
    fn phrase_memory_and_weights_are_bounded() {
        let mut context = PhraseContext::default();
        context.retain("my");
        context.retain("keyboard");
        // Exercise both reaching the limit and incrementing past it without
        // scoring hundreds of thousands of unrelated context predictions.
        let pairs = Arc::make_mut(&mut context.pairs);
        *pairs.get_mut("my").unwrap().get_mut("keyboard").unwrap() = u16::MAX - 1;
        for _ in 0..2 {
            context.retain("my");
            context.retain("keyboard");
            assert_eq!(context.pairs["my"]["keyboard"], u16::MAX);
        }
        context.retain("my");
        assert_eq!(context.boost("keyboard"), 3.0);
        for a in 'a'..='z' {
            for b in 'a'..='z' {
                context.retain(&format!("word{a}{b}"));
            }
        }
        assert_eq!(context.pair_count, 256);
        let snapshot = context.clone();
        context.retain("unseen");
        assert!(Arc::ptr_eq(&context.pairs, &snapshot.pairs));
        assert_eq!(context.previous_word(), Some("unseen"));
        assert_eq!(snapshot.previous_word(), Some("wordzz"));
        assert_eq!(context.pairs.values().map(HashMap::len).sum::<usize>(), 256);
        assert_eq!(context.pairs["my"]["keyboard"], u16::MAX);
    }

    #[test]
    fn shared_context_matches_unshared_after_advancing_and_clearing() {
        let model = "at the\t10\nat the bank\t9\nbank\t10\nthe\t80\nthe bank\t20\n";
        for mut context in [PhraseContext::default(), PhraseContext::with_model(model)] {
            let mut reference = context.clone();
            for word in "at the bank she sent me the latest email היא שלחה לי את הקישור we are at the # at the".split_whitespace() {
                let snapshot = context.clone();
                let before = snapshot.previous_word().map(str::to_owned);
                reference.observe(word, false);
                context.observe(word, false);
                assert_eq!(snapshot.previous_word(), before.as_deref());
                assert_eq!(context.previous_word(), reference.previous_word());
                for next in ["bank", "band", "email", "ההודעה", "link"] {
                    assert_eq!(context.offer_boost(next), reference.offer_boost(next));
                    assert_eq!(context.automatic_discount(next), reference.automatic_discount(next));
                }
            }
            let snapshot = context.clone();
            context.clear();
            assert_eq!(context.previous_word(), None);
            assert_eq!(snapshot.previous_word(), Some("the"));
            for word in ["at", "the"] {
                context.observe(word, false);
            }
            assert_eq!(snapshot.boost("bank"), context.boost("bank"));
        }
    }

    #[test]
    fn phrase_snapshots_keep_their_own_evidence_across_learning_and_reset() {
        let mut context = PhraseContext::default();
        for word in ["my", "keyboards", "my"] {
            context.retain(word);
        }
        let snapshot = context.clone();
        assert!(Arc::ptr_eq(&snapshot.pairs, &context.pairs));
        context.retain("keyboards");
        context.retain("my");
        assert_eq!(snapshot.pairs["my"]["keyboards"], 1);
        assert_eq!(context.pairs["my"]["keyboards"], 2);
        context.forget_learning();
        assert_eq!(context.pair_count, 0);
        assert!(context.pairs.is_empty());
        assert_eq!(snapshot.pair_count, 2);
    }

    #[test]
    fn a_completion_must_be_a_dictionary_word() {
        // The frequency list is corpus-derived and full of junk tokens; a
        // completion has to be a word, not merely something people have typed.
        let d = dict(&["helmet"]);
        let f = freq(&[("helo", 100), ("helmet", 9_000)]);
        assert_eq!(finish("hel", d, f).as_deref(), Some("helmet"));
    }

    #[test]
    fn configured_completion_rank_limit_is_respected() {
        let d = dict(&["helot"]);
        let f = freq(&[("helot", 45_000)]);
        assert!(completions_with("hel", d, f, 3, 30_000).is_empty());
        assert_eq!(finish("hel", d, f).as_deref(), Some("helot"));
    }

    #[test]
    fn short_explicit_prefixes_complete_exactly_with_broader_rank_coverage() {
        let d = dict(&["helium", "שלום"]);
        let f = freq(&[("helium", 80_000), ("שלום", 80_000)]);
        for (prefix, word, typo) in [("he", "helium", "hx"), ("של", "שלום", "שז")] {
            assert_eq!(finish(prefix, d, f).as_deref(), Some(word));
            assert!(offers(typo, d, f).is_empty(), "two-letter typo {typo}");
            assert!(completions_with(prefix, d, f, 3, 100_000).is_empty());
            assert!(completions_with(prefix, d, f, 2, 75_000).is_empty());
        }
    }

    #[test]
    fn ineligible_exact_matches_do_not_block_short_prefix_recovery() {
        let d = dict(&["tehran", "term"]);
        let f = freq(&[("tehran", 500), ("term", 1_000)]);
        let complete = |d, f, saved: &[String], exclude| {
            completions_from(
                "teh",
                d,
                f,
                2,
                10_000,
                saved,
                Ranking {
                    exclude,
                    ..Ranking::default()
                },
            )
        };
        assert_eq!(complete(d, f, &[], None), ["tehran"]);
        assert_eq!(complete(d, f, &[], Some("tehran")), ["term"]);

        let d = dict(&["term"]);
        let f = freq(&[("term", 1_000)]);
        let oversized = format!("teh{}", "a".repeat(crate::types::MAX_WORD_KEYS));
        for word in [oversized.as_str(), "tehשלום", "tehran"] {
            assert_eq!(
                complete(d, f, &[word.into()], Some("tehran")),
                ["term"],
                "{word}"
            );
        }
    }

    #[test]
    fn bounded_prefix_search_matches_dense_alignment() {
        fn reference(a: &[char], b: &[char]) -> bool {
            let mut d = [[0usize; 8]; 8];
            for i in 0..=a.len() {
                for j in 0..=b.len() {
                    if i == 0 || j == 0 {
                        d[i][j] = i + j;
                        continue;
                    }
                    d[i][j] = (d[i - 1][j] + 1)
                        .min(d[i][j - 1] + 1)
                        .min(d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
                    if i >= 2 && j >= 2 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                        d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
                    }
                }
            }
            d[a.len()][..=b.len()].iter().any(|&cost| cost <= 2)
        }
        // Exhaustive binary strings through seven scalars. Include multibyte
        // letters, overlapping swaps, repeated letters and empty suffixes.
        let words: Vec<_> = (1u16..256)
            .map(|n| {
                let word = format!("{n:b}")[1..].replace('1', "א");
                (word.chars().collect::<Vec<_>>(), word)
            })
            .collect();
        for (typed, prefix) in &words {
            for (candidate, word) in &words {
                assert_eq!(
                    within_two_prefix_edits(typed, word),
                    reference(typed, candidate),
                    "{prefix:?} / {word:?}"
                );
            }
        }
    }

    #[test]
    fn long_prefixes_recover_two_errors_in_both_languages() {
        let d = dict(&["keyboard", "אוניברסיטה"]);
        let f = freq(&[("keyboard", 1_000), ("אוניברסיטה", 1_000)]);
        for (prefix, word) in [
            ("keybaot", "keyboard"),
            ("keybbax", "keyboard"),
            ("keyord", "keyboard"),
            ("keybxxoard", "keyboard"),
            ("אוניבסוט", "אוניברסיטה"),
        ] {
            let typed: Vec<_> = prefix.chars().collect();
            assert!(within_two_prefix_edits(&typed, word), "{prefix} / {word}");
            if word.chars().count() > typed.len() {
                assert!(
                    offers(prefix, d, f).iter().any(|offer| offer == word),
                    "{prefix}"
                );
            } else {
                assert!(offers(prefix, d, f).is_empty(), "must lengthen {prefix}");
            }
        }
        for prefix in [
            "keyxxxx",
            "kexbxx",
            "xeybaor",
            "keyxx",
            "אוניבxxx",
            "אוניבסוט1",
        ] {
            assert!(offers(prefix, d, f).is_empty(), "{prefix}");
        }
        // Very short candidate words and the longest edited prefix stay bounded.
        assert!(!within_two_prefix_edits(
            &['a'; MAX_EDITED_PREFIX_LEN],
            "ab"
        ));
        assert!(within_two_prefix_edits(
            &"abcdefghijklmnopqrxx".chars().collect::<Vec<_>>(),
            "abcdefghijklmnopqrstuv"
        ));
    }

    #[test]
    fn two_error_completion_preserves_exact_ranking_and_saved_vocabulary() {
        let d = dict(&["keybaotter", "keyboard"]);
        let f = freq(&[("keybaotter", 500), ("keyboard", 1_000)]);
        assert_eq!(offers("keybaot", d, f), ["keybaotter", "keyboard"]);
        let saved = vec!["keyboard".to_owned()];
        assert_eq!(
            completions_from(
                "keybaot",
                dict(&[]),
                Freq::EMPTY,
                2,
                100_000,
                &saved,
                Ranking::default()
            ),
            ["keyboard"]
        );
        assert!(!completions_with("keybaot", d, f, 2, 400)
            .iter()
            .any(|word| word == "keyboard"));
    }

    #[test]
    fn never_completes_a_word_to_itself() {
        let d = dict(&["help"]);
        let f = freq(&[("help", 140)]);
        assert_eq!(finish("help", d, f), None);
    }

    #[test]
    fn a_prefix_with_no_common_word_is_left_alone() {
        let d = dict(&["hello"]);
        let f = freq(&[("hello", 500)]);
        assert_eq!(finish("zqx", d, f), None);
    }

    #[test]
    fn short_and_non_alphabetic_prefixes_are_skipped() {
        let d = dict(&["hello", "the"]);
        let f = freq(&[("hello", 500), ("the", 0)]);
        // One letter matches thousands of words; completing it is a coin flip.
        assert_eq!(finish("t", d, f), None);
        // Digits mean an identifier, not a word being reached for.
        assert_eq!(finish("hel2", d, f), None);
    }

    #[test]
    fn candidates_come_back_in_offer_order_for_the_cycle() {
        let d = dict(&["help", "hello", "helmet", "helicopter", "helpless"]);
        let f = freq(&[
            ("help", 140),
            ("hello", 500),
            ("helmet", 9_000),
            ("helicopter", 12_000),
            ("helpless", 25_000),
        ]);
        let offers = offers("hel", d, f);
        assert_eq!(offers.first().map(String::as_str), Some("help"));
        assert!(offers.len() <= MAX_CANDIDATES);
        // A tap must never offer the same word twice, or the cycle stalls.
        let unique: std::collections::HashSet<&String> = offers.iter().collect();
        assert_eq!(unique.len(), offers.len());
    }

    #[test]
    fn productive_hebrew_completions_use_supported_exact_prefixes() {
        let d = dict(&["מקלדת", "מחשבים", "תוכנה", "מערכות", "וכשמקלחת"]);
        let f = freq(&[
            ("מקלדת", 500),
            ("מחשבים", 1_000),
            ("תוכנה", 2_000),
            ("מערכות", 3_000),
            ("וכשמקלחת", 20_000),
            ("מתיכוון", 50),
        ]);
        for (prefix, expected) in [
            ("וכשמקל", "וכשמקלדת"),
            ("במחש", "במחשבים"),
            ("מהתוכ", "מהתוכנה"),
            ("כשמער", "כשמערכות"),
            ("ולמקל", "ולמקלדת"),
            ("לכשהמקל", "לכשהמקלדת"),
        ] {
            let all = completions_from(
                prefix,
                d,
                f,
                3,
                30_000,
                &[],
                Ranking {
                    all: true,
                    ..Ranking::default()
                },
            );
            assert!(
                all.iter().any(|word| word == expected),
                "missing {expected}: {all:?}"
            );
            assert_eq!(all.iter().filter(|word| *word == expected).count(), 1);
        }
        let all = completions_from(
            "וכשמקל",
            d,
            f,
            3,
            30_000,
            &[],
            Ranking {
                all: true,
                ..Ranking::default()
            },
        );
        assert_eq!(
            all[0], "וכשמקלחת",
            "direct evidence precedes inferred forms"
        );
        for prefix in ["הבמקל", "ווומקל", "במתי"] {
            assert!(
                completions_from(prefix, d, f, 3, 30_000, &[], Ranking::default()).is_empty(),
                "inferred an unsupported form for {prefix}"
            );
        }
        let saved = vec!["מקלדית".to_owned()];
        assert!(completions_from(
            "ובמקל",
            d,
            f,
            3,
            30_000,
            &saved,
            Ranking {
                all: true,
                ..Ranking::default()
            }
        )
        .contains(&"ובמקלדית".to_owned()));
    }

    #[test]
    fn productive_hebrew_forms_are_reachable_across_ranked_vocabulary() {
        let d = crate::dictionary::he_dict();
        let f = crate::dictionary::he_freq();
        let mut stems = Vec::new();
        f.for_each_with_prefix("", |word, rank| {
            if rank <= 30_000
                && (4..=14).contains(&word.chars().count())
                && word.chars().all(|c| ('א'..='ת').contains(&c))
                && d.contains(word)
            {
                stems.push(word.to_owned());
            }
        });
        let mut checked = 0;
        for stem in stems.iter().step_by(211) {
            for attached in ["ב", "ל", "ש", "וב", "מה", "כשה", "ושל", "וכשמ", "לכשה"]
            {
                let expected = format!("{attached}{stem}");
                if d.contains(&expected) {
                    continue;
                }
                let prefix = format!(
                    "{attached}{}",
                    stem.chars()
                        .take(stem.chars().count() - 1)
                        .collect::<String>()
                );
                let all = completions_from(
                    &prefix,
                    d,
                    f,
                    3,
                    30_000,
                    &[],
                    Ranking {
                        all: true,
                        ..Ranking::default()
                    },
                );
                assert!(
                    all.iter().any(|word| word == &expected),
                    "missing {expected} for {prefix}"
                );
                checked += 1;
            }
        }
        assert!(checked >= 200, "only {checked} unlisted forms checked");
        eprintln!(
            "Hebrew completion coverage: {checked} sampled unlisted productive forms reachable."
        );
    }

    #[test]
    fn full_completion_pool_keeps_every_ranked_choice_and_first_page_order() {
        let words = [
            "prefixa",
            "prefixab",
            "prefixabc",
            "prefixabcd",
            "prefixabcde",
            "prefixabcdef",
            "prefixabcdefg",
            "prefixabcdefgh",
            "prefixabcdefghi",
        ];
        let d = dict(&words);
        let entries: Vec<_> = words
            .iter()
            .enumerate()
            .map(|(rank, &word)| (word, rank as u32 * 100))
            .collect();
        let f = freq(&entries);
        let first = offers("pref", d, f);
        let all = completions_from(
            "pref",
            d,
            f,
            3,
            30_000,
            &[],
            Ranking {
                all: true,
                ..Ranking::default()
            },
        );
        assert_eq!(&all[..MAX_CANDIDATES], first);
        assert_eq!(all.len(), words.len());
        for word in words {
            assert_eq!(all.iter().filter(|offer| *offer == word).count(), 1);
        }
        for _ in 0..8 {
            assert_eq!(
                all,
                completions_from(
                    "pref",
                    d,
                    f,
                    3,
                    30_000,
                    &[],
                    Ranking {
                        all: true,
                        ..Ranking::default()
                    },
                )
            );
        }
    }

    #[test]
    fn ranked_vocabulary_is_reachable_across_sampled_prefix_families() {
        let mut checked = 0;
        let mut recovered = 0;
        for (dict, freq, english) in [
            (
                crate::dictionary::en_dict(),
                crate::dictionary::en_freq(),
                true,
            ),
            (
                crate::dictionary::he_dict(),
                crate::dictionary::he_freq(),
                false,
            ),
        ] {
            let mut words = Vec::new();
            freq.for_each_with_prefix("", |word, rank| {
                let len = word.chars().count();
                if rank <= 30_000
                    && (4..=20).contains(&len)
                    && dict.contains(word)
                    && word.chars().all(|c| {
                        if english {
                            c.is_ascii_lowercase()
                        } else {
                            ('א'..='ת').contains(&c)
                        }
                    })
                {
                    words.push(word.to_owned());
                }
            });
            for word in words.iter().step_by(97) {
                let len = word.chars().count();
                for prefix_len in [3, (len / 2).max(3), len - 1] {
                    let prefix: String = word.chars().take(prefix_len).collect();
                    let all = completions_from(
                        &prefix,
                        dict,
                        freq,
                        3,
                        30_000,
                        &[],
                        Ranking {
                            all: true,
                            ..Ranking::default()
                        },
                    );
                    assert!(all.contains(word), "unreachable {word:?} from {prefix:?}");
                    recovered +=
                        usize::from(!all.iter().take(MAX_CANDIDATES).any(|offer| offer == word));
                    checked += 1;
                }
            }
        }
        assert!(checked > 1_000, "coverage unexpectedly small: {checked}");
        assert!(
            recovered > 100,
            "later pages must recover broad vocabulary: {recovered}"
        );
        eprintln!("Completion coverage: {checked} prefix/word pairs reachable; {recovered} require later pages.");
        let d = dict(&["electroencephalographically"]);
        assert_eq!(
            offers("electroencephalographical", d, Freq::EMPTY),
            ["electroencephalographically"]
        );
    }

    #[test]
    fn full_pool_reaches_sampled_dictionary_words_without_frequency_evidence() {
        let mut checked = 0;
        for (dictionary, english) in [
            (crate::dictionary::en_dict(), true),
            (crate::dictionary::he_dict(), false),
        ] {
            let mut sampled = Vec::new();
            let mut index = 0;
            dictionary.for_each_with_prefix("", |word| {
                if index % 4093 == 0 {
                    sampled.push(word.to_owned());
                }
                index += 1;
            });
            for word in &sampled {
                if word.chars().count() < 4
                    || word.chars().count() > crate::types::MAX_WORD_KEYS
                    || !word.chars().all(|c| {
                        if english {
                            c.is_ascii_lowercase()
                        } else {
                            ('א'..='ת').contains(&c)
                        }
                    })
                {
                    continue;
                }
                let prefix: String = word.chars().take(3).collect();
                let all = completions_from(
                    &prefix,
                    dictionary,
                    Freq::EMPTY,
                    3,
                    0,
                    &[],
                    Ranking {
                        all: true,
                        ..Ranking::default()
                    },
                );
                assert!(all.iter().any(|offer| offer == word), "{prefix}: {word}");
                checked += 1;
            }
        }
        assert!(checked >= 180, "dictionary coverage shrank: {checked}");
    }

    #[test]
    fn full_pool_reaches_rare_dictionary_words_from_short_exact_prefixes() {
        for (prefix, words, near, typo, too_short) in [
            (
                "specific",
                ["specificity", "specifically", "specifics"],
                "specif",
                "specifx",
                "spe",
            ),
            (
                "משמעות",
                ["משמעותיות", "משמעותיים", "משמעותית"],
                "משמעו",
                "משמוע",
                "משמ",
            ),
        ] {
            let d = dict(&words);
            let f = freq(&[(words[2], 45_000)]);
            let all = |typed: &str| {
                completions_from(
                    typed,
                    d,
                    f,
                    3,
                    30_000,
                    &[],
                    Ranking {
                        all: true,
                        ..Ranking::default()
                    },
                )
            };
            let actual = all(prefix);
            for word in words {
                assert!(
                    actual.iter().any(|offer| offer == word),
                    "{prefix}: {actual:?}"
                );
            }
            assert!(!all(near).is_empty(), "{near}");
            assert!(all(typo).is_empty(), "rare fallback edited {typo}");
            assert!(words
                .iter()
                .all(|word| all(too_short).contains(&word.to_string())));
            for noisy in [
                format!("{prefix}1"),
                format!("{prefix}_"),
                format!("{prefix}/"),
            ] {
                assert!(all(&noisy).is_empty(), "{noisy}");
            }
        }
        let d = dict(&["abcdeabcdefghijklmn", "abcdef", "abcdegh"]);
        let f = freq(&[("abcdef", 29_999), ("abcdegh", 45_000)]);
        assert_eq!(offers("abcde", d, f), ["abcdef", "abcdegh"]);
        assert!(offers("abcd", d, Freq::EMPTY).is_empty());
    }

    #[test]
    fn a_longer_completion_beats_an_equally_common_short_one() {
        // Equal frequency still gives a bounded advantage to useful savings;
        // this does not remove the short candidate's frequency weight.
        let d = dict(&["tomorrow", "tome"]);
        let f = freq(&[("tomorrow", 900), ("tome", 900)]);
        assert_eq!(finish("tom", d, f).as_deref(), Some("tomorrow"));
    }

    #[test]
    fn frequency_still_dominates_a_lopsided_pair() {
        // Four extra letters do not buy a word that nobody types: `tomorrow` is
        // an order of magnitude commoner, so it wins despite saving less.
        let d = dict(&["tomorrow", "tomographies"]);
        let f = freq(&[("tomorrow", 900), ("tomographies", 29_000)]);
        assert_eq!(finish("tomo", d, f).as_deref(), Some("tomorrow"));
    }

    #[test]
    fn undone_words_are_left_alone_for_the_session() {
        assert!(!suppressed("hostname"));
        suppress("Hostname");
        // Folded, because the buffer's reading is always lowercase.
        assert!(suppressed("hostname"));
        assert!(!suppressed("hostnames"));
    }

    #[test]
    fn unlisting_puts_a_word_back_in_play() {
        // The other half of the toggle: what one double-tap retired, the next
        // one on the same word un-retires.
        suppress("postgres");
        assert!(suppressed("postgres"));
        unlist("Postgres");
        assert!(!suppressed("postgres"));
    }

    #[test]
    fn rewriting_the_ignore_file_touches_only_the_listed_word() {
        let before = "# my words\nhostname\n\n  Postgres  \nkubectl\n";
        let after = without_word(before, "postgres");
        assert_eq!(after, "# my words\nhostname\n\nkubectl\n");

        // Comments are copied through even when they read like the word …
        assert_eq!(
            without_word("# postgres\nfoo\n", "postgres"),
            "# postgres\nfoo\n"
        );
        // … and a word that is not there leaves the file byte-identical.
        assert_eq!(without_word(before, "redis"), before);
    }

    #[cfg(unix)]
    #[test]
    fn ignore_rewrite_preserves_managed_and_temporary_symlinks() {
        use std::os::unix::fs::symlink;

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "recast-ignore-symlinks-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ignore.txt");
        let target = dir.join("managed.txt");
        let before = "# managed words\npostgres\nhostname\n";
        let after = "# managed words\nhostname\n";

        std::fs::write(&path, before).unwrap();
        remove_from_ignore_path(&path, "postgres");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after);

        std::fs::remove_file(&path).unwrap();
        std::fs::write(&target, before).unwrap();
        symlink(&target, &path).unwrap();
        remove_from_ignore_path(&path, "postgres");
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), before);

        // A stale temporary link must never redirect the replacement write.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, before).unwrap();
        let unrelated = dir.join("unrelated.txt");
        std::fs::write(&unrelated, "keep this file\n").unwrap();
        let old_temp = path.with_extension("txt.tmp");
        symlink(&unrelated, &old_temp).unwrap();
        remove_from_ignore_path(&path, "postgres");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
        assert_eq!(
            std::fs::read_to_string(&unrelated).unwrap(),
            "keep this file\n"
        );
        assert!(std::fs::symlink_metadata(&old_temp)
            .unwrap()
            .file_type()
            .is_symlink());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn listing_a_word_never_joins_it_to_the_line_before() {
        assert_eq!(appended_line("one\r\ntwo", "hostname"), "\r\nhostname\r\n");
        assert_eq!(appended_line("", "hostname"), "hostname\n");
        assert_eq!(appended_line("kubectl\n", "hostname"), "hostname\n");
        // A last line with no newline of its own gets one first, or both
        // entries would be lost to `kubectlhostname`.
        assert_eq!(appended_line("kubectl", "hostname"), "\nhostname\n");
    }

    #[test]
    fn tab_separated_expansions_preserve_equals_in_the_value() {
        let table = parse_abbreviations("sig\tname = title\ncode = x\ty = z\n");
        assert_eq!(table.get("sig").map(String::as_str), Some("name = title"));
        assert_eq!(table.get("code").map(String::as_str), Some("x\ty = z"));
    }

    #[test]
    fn rule_lookup_preserves_unicode_lowercasing() {
        for token in ["lowercase", "API_v2", "שלום", "ǅ", "İ", "ΟΣ"] {
            assert_eq!(fold_for_lookup(token), token.to_lowercase());
        }
    }

    #[test]
    fn invalid_abbreviations_do_not_discard_other_rules() {
        let table = parse_abbreviations(
            "bad = before\0after\ngood = שלום🙂\nbad\0key = text\n\
             two words = value\ncr = a\rb\nesc = a\x1bb\nline = a\u{2028}b\npara = a\u{2029}b\n",
        );
        assert_eq!(table.len(), 1);
        assert_eq!(table.get("good").map(String::as_str), Some("שלום🙂"));
    }

    #[test]
    fn parses_the_abbreviation_file() {
        let table = parse_abbreviations(
            "# my shortcuts\n\
             btw = by the way\n\
             \n\
             TY\tthank you\n\
             addr=1 Main Street, Tel Aviv\n\
             broken line with no separator\n\
             empty =\n",
        );
        assert_eq!(table.get("btw").map(String::as_str), Some("by the way"));
        // Keys are folded to lowercase to match the (lowercase) key buffer …
        assert_eq!(table.get("ty").map(String::as_str), Some("thank you"));
        // … while the expansion keeps exactly what was written.
        assert_eq!(
            table.get("addr").map(String::as_str),
            Some("1 Main Street, Tel Aviv")
        );
        assert!(!table.contains_key("empty"), "a valueless line is skipped");
        assert_eq!(table.len(), 3, "comments and junk lines are skipped");
    }

    #[test]
    fn parses_the_ignore_list() {
        let list = parse_ignore_list("# jargon\nhostname\n\n  Postgres  \n");
        assert!(list.contains("hostname"));
        assert!(list.contains("postgres"), "trimmed and lowercased");
        assert_eq!(list.len(), 2);
    }
}

/// Against the real embedded lists, the way `spell::real_data` is: the unit
/// tests above pin the *rules*, these pin what the rules actually do to the
/// data we ship. A threshold change that looks harmless in isolation shows up
/// here.
#[cfg(test)]
mod real_data {
    use super::*;
    use crate::dictionary::{en_dict, en_freq};

    fn offers(prefix: &str) -> Vec<String> {
        completions_with(
            prefix,
            en_dict(),
            en_freq(),
            crate::config::DEFAULT_COMPLETE_MIN_LEN,
            crate::config::DEFAULT_COMPLETE_MAX_RANK,
        )
    }

    #[test]
    fn useful_exact_matches_survive_common_near_misses() {
        for (prefix, expected) in [
            ("func", "function"),
            ("repl", "replace"),
            ("keyb", "keyboard"),
            ("java", "javascript"),
            ("dock", "docker"),
            ("kube", "kubernetes"),
            ("impl", "implementation"),
            ("data", "database"),
        ] {
            assert_eq!(offers(prefix)[0], expected, "{prefix}");
        }
        assert!(offers("deve").iter().all(|word| word.starts_with("deve")));
        for (prefix, expected) in [
            ("מקל", "מקלדת"),
            ("תזכ", "תזכורת"),
            ("קיש", "קישור"),
            ("הגדר", "הגדרות"),
        ] {
            let words = completions_with(
                prefix,
                crate::dictionary::he_dict(),
                crate::dictionary::he_freq(),
                2,
                100_000,
            );
            assert!(
                words.iter().any(|word| word == expected),
                "{prefix}: {words:?}"
            );
        }
    }

    #[test]
    fn written_vocabulary_is_sorted_unique_and_reachable() {
        let mut previous = "";
        for word in include_str!("completion_words.txt").lines() {
            assert!(word > previous, "{word}");
            previous = word;
            let len = if word.is_ascii() { 4 } else { 3 };
            let prefix: String = word.chars().take(len).collect();
            let words = completions_with(&prefix, Dict::of(&[]), Freq::EMPTY, 2, 100_000);
            assert!(words.iter().any(|w| w == word), "{prefix}: {word}");
        }
    }

    #[test]
    fn phrases_can_outweigh_common_short_completions() {
        for (previous, prefix, expected) in [
            ("artificial", "in", "intelligence"),
            ("machine", "lea", "learning"),
            ("best", "reg", "regards"),
            ("good", "mo", "morning"),
        ] {
            let mut context = PhraseContext::default();
            context.observe(previous, false);
            let words = completions_in_context(prefix, en_dict(), en_freq(), Some(&context));
            assert_eq!(words[0], expected, "{previous} {prefix}");
        }
    }

    #[test]
    fn finishes_everyday_words() {
        assert_eq!(offers("hel").first().map(String::as_str), Some("help"));
        assert_eq!(offers("typ").first().map(String::as_str), Some("type"));
        let hebrew = completions_with(
            "שלו",
            crate::dictionary::he_dict(),
            crate::dictionary::he_freq(),
            3,
            30_000,
        );
        assert_eq!(hebrew.first().map(String::as_str), Some("שלום"));
        assert_eq!(offers("tomo").first().map(String::as_str), Some("tomorrow"));
        assert_eq!(
            offers("gove").first().map(String::as_str),
            Some("government")
        );
        assert_eq!(
            offers("unde").first().map(String::as_str),
            Some("understand")
        );
        assert_eq!(
            offers("recei").first().map(String::as_str),
            Some("received")
        );
    }

    #[test]
    fn a_crowded_prefix_offers_a_cycle_worth_of_guesses() {
        // The point of the cycle: `hel` is genuinely ambiguous, so the first
        // guess being wrong has to be cheap rather than unlikely.
        let offers = offers("hel");
        assert_eq!(offers.len(), MAX_CANDIDATES);
        for word in ["hello", "helping"] {
            assert!(
                offers.iter().any(|w| w == word),
                "{word} missing: {offers:?}"
            );
        }
    }

    #[test]
    fn curated_technical_vocabulary_is_reachable_without_frequency_entries() {
        let mut checked = 0;
        technical_words().for_each_with_prefix("", |word| {
            if word.len() <= 3 || !word.bytes().all(|c| c.is_ascii_lowercase()) {
                return;
            }
            let prefix = &word[..3];
            let all = completions_from(
                prefix,
                en_dict(),
                en_freq(),
                3,
                30_000,
                &[],
                Ranking {
                    all: true,
                    ..Ranking::default()
                },
            );
            assert!(all.iter().any(|offer| offer == word), "{prefix}: {word}");
            checked += 1;
        });
        assert!(checked > 150, "curated coverage shrank: {checked}");
    }

    #[test]
    fn full_pool_keeps_bounded_ranking_in_both_languages_and_recovers_hidden_choices() {
        for (d, f, prefixes) in [
            (
                en_dict(),
                en_freq(),
                ["hel", "com", "unde", "differ", "devel"],
            ),
            (
                crate::dictionary::he_dict(),
                crate::dictionary::he_freq(),
                ["שלו", "אמר", "מאחו", "משמעות", "פוליטי"],
            ),
        ] {
            let mut recovered = 0;
            for prefix in prefixes {
                let bounded = completions_with(prefix, d, f, 3, 30_000);
                let all = completions_from(
                    prefix,
                    d,
                    f,
                    3,
                    30_000,
                    &[],
                    Ranking {
                        all: true,
                        ..Ranking::default()
                    },
                );
                assert!(all.starts_with(&bounded), "{prefix}: {all:?}");
                assert!(all.len() > bounded.len(), "{prefix}");
                let unique: HashSet<_> = all.iter().collect();
                assert_eq!(unique.len(), all.len(), "{prefix}");
                f.for_each_with_prefix(prefix, |word, rank| {
                    if rank <= 30_000
                        && word.chars().count() > prefix.chars().count()
                        && d.contains(word)
                    {
                        assert!(all.iter().any(|offer| offer == word), "{prefix}: {word}");
                    }
                });
                recovered += all.len() - bounded.len();
            }
            assert!(recovered > 10);
        }
    }

    #[test]
    fn streaming_and_direct_prefix_search_match_materialized_edits() {
        for prefix in [
            "abc",
            "aaaa",
            "letter",
            "keyboadr",
            "אבא",
            "מקלדת",
            "שלווום",
        ] {
            let english = prefix.is_ascii();
            let reference = super::edited_prefixes(prefix, english);
            let mut streamed = HashSet::new();
            super::visit_edited_prefixes(prefix, english, usize::MAX, |run| {
                streamed.insert(run.to_owned());
            });
            assert_eq!(streamed, reference);
            for run in reference
                .iter()
                .map(String::as_str)
                .chain(["", "xx", "ab3", "מקל׳", "abc#"])
            {
                for suffix in ["", "xyz", "ת", "3", "'"] {
                    let word = format!("{run}{suffix}");
                    let expected = reference.iter().any(|p| word.starts_with(p));
                    assert_eq!(
                        super::matches_edited_prefix(prefix, &word, english),
                        expected,
                        "{prefix} {word}"
                    );
                }
            }
        }
    }

    #[test]
    fn opening_runs_and_anchor_preserve_every_single_edit() {
        for prefix in ["internatio", "commnui", "aaaaaa", "מהתלמי", "אוניבסוט"] {
            let english = prefix.is_ascii();
            let anchor = super::edit_anchor(prefix, prefix.chars().count()).unwrap();
            let mut runs = HashSet::new();
            super::visit_edited_prefixes(prefix, english, 2, |run| {
                runs.insert(run.to_owned());
            });
            for run in super::edited_prefixes(prefix, english) {
                let word = format!("{run}xyz");
                assert!(
                    runs.iter().any(|p| word.starts_with(p))
                        || (word.starts_with(anchor)
                            && super::matches_edited_prefix(prefix, &word, english)),
                    "{prefix} / {word}"
                );
            }
        }
    }

    #[test]
    fn edited_runs_cover_exact_and_changed_endings_in_both_languages() {
        for (prefix, endings) in [
            ("key", ["keyboard", "keeps", "keayboard", "keyxboard"]),
            ("שלו", ["שלום", "שלם", "שליו", "שלוח"]),
        ] {
            let runs = super::edited_prefixes(prefix, prefix.is_ascii());
            for word in endings {
                assert!(
                    runs.iter().any(|run| word.starts_with(run)),
                    "{prefix} / {word}"
                );
            }
        }
    }

    #[test]
    fn every_offer_is_longer_than_what_was_typed() {
        // A candidate that saves nothing is worse than no candidate: it costs
        // the tap and hands back the same word.
        for prefix in ["hel", "com", "dev", "imp", "thr", "abo"] {
            for word in offers(prefix) {
                assert!(word.len() > prefix.len(), "{prefix} -> {word}");
                assert!(
                    word.starts_with(prefix)
                        || super::edited_prefixes(prefix, true)
                            .iter()
                            .any(|p| word.starts_with(p)),
                    "{prefix} -> {word}"
                );
            }
        }
    }

    #[test]
    fn gibberish_and_identifiers_are_left_alone() {
        assert!(offers("zqxj").is_empty());
        // A prefix more than one edit from any word must still decline.
        assert!(offers("qwrt").is_empty());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod watch_tests {
    use super::*;
    use nix::sys::inotify::{InitFlags, Inotify};

    #[test]
    fn linked_config_ancestor_uses_polling() {
        let dir = config_dir().unwrap().join("linked-ancestor-test");
        let real = dir.join("target/recast");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.join("config");
        std::os::unix::fs::symlink(real.parent().unwrap(), &link).unwrap();
        assert!(watch_crosses_symlink(&link.join("recast")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The flag set in `watch_forever` is the whole design decision there, and
    /// getting it wrong fails silently — the watcher runs, blocks, and simply
    /// never notices a save. The two cases below are the two ways editors
    /// actually write a file, and both have to land.
    #[test]
    fn both_kinds_of_save_are_noticed() {
        let dir = std::env::temp_dir().join(format!("recast-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");

        let inotify = Inotify::init(InitFlags::IN_NONBLOCK).expect("inotify");
        inotify.add_watch(&dir, watch_flags()).expect("watch");

        let named = |events: Vec<nix::sys::inotify::InotifyEvent>| -> Vec<String> {
            events
                .iter()
                .filter_map(|e| e.name.as_ref()?.to_str().map(str::to_owned))
                .collect()
        };

        // 1. Saved in place — what `echo >>` and most simple editors do.
        std::fs::write(dir.join("abbrev.txt"), "btw = by the way\n").expect("write");
        let seen = named(inotify.read_events().expect("events"));
        assert!(
            seen.iter().any(|n| n == "abbrev.txt"),
            "an in-place save went unnoticed: {seen:?}"
        );

        // 2. Written elsewhere and renamed over the target — what vim, emacs
        //    and every "atomic save" does. This is the case a watch on the
        //    *file* would miss, because the inode it was watching is gone.
        let tmp = dir.join(".abbrev.txt.swp");
        std::fs::write(&tmp, "btw = by the way\nomw = on my way\n").expect("write tmp");
        let _ = inotify
            .read_events()
            .expect("drain the temp file's own events");
        std::fs::rename(&tmp, dir.join("abbrev.txt")).expect("rename over");
        let seen = named(inotify.read_events().expect("events"));
        assert!(
            seen.iter().any(|n| n == "abbrev.txt"),
            "a rename-over save went unnoticed: {seen:?}"
        );

        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.join("abbrev.txt"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(watch_once(&inotify).unwrap(), WatchEvent::Reload);

        // Renaming a list to a backup removes its rules just like deleting it.
        std::fs::rename(dir.join("abbrev.txt"), dir.join("abbrev.bak")).unwrap();
        assert_eq!(watch_once(&inotify).unwrap(), WatchEvent::Reload);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_nameless_ignored_event_retires_the_watch() {
        let dir = std::env::temp_dir().join(format!("recast-ignored-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let inotify = Inotify::init(InitFlags::IN_NONBLOCK).unwrap();
        let watch = inotify.add_watch(&dir, watch_flags()).unwrap();
        inotify.rm_watch(watch).unwrap();
        assert_eq!(watch_once(&inotify).unwrap(), WatchEvent::Lost);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replacement_directories_reload_existing_lists_and_keep_polling() {
        // Reloading process-global tables must not interfere with other tests.
        const CHILD: &str = "RECAST_DIRECTORY_WATCH_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "complete::watch_tests::replacement_directories_reload_existing_lists_and_keep_polling",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let dir = config_dir().unwrap();
        let moved = dir.with_extension("moved");
        for move_old in [false, true] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("abbrev.txt"), "btw = old expansion\n").unwrap();
            std::fs::write(dir.join("ignore.txt"), "oldword\n").unwrap();
            reload_user_files();
            assert_eq!(abbreviation("btw").as_deref(), Some("old expansion"));
            assert!(ignored("oldword"));

            let inotify = Inotify::init(InitFlags::IN_NONBLOCK).unwrap();
            inotify.add_watch(&dir, watch_flags()).unwrap();
            if move_old {
                std::fs::rename(&dir, &moved).unwrap();
            } else {
                std::fs::remove_dir_all(&dir).unwrap();
            }
            std::fs::create_dir_all(&dir).unwrap();
            // All edits precede fallback initialization: accepting them as its
            // baseline without reloading would leave the old tables forever.
            std::fs::write(dir.join("abbrev.txt"), "btw = new expansion\n").unwrap();
            std::fs::write(dir.join("ignore.txt"), "newword\n").unwrap();
            assert_eq!(watch_once(&inotify).unwrap(), WatchEvent::Lost);

            let last = poll_once(None);
            assert_eq!(abbreviation("btw").as_deref(), Some("new expansion"));
            assert!(!ignored("oldword"));
            assert!(ignored("newword"));
            std::fs::remove_file(dir.join("ignore.txt")).unwrap();
            let last = poll_once(Some(last));
            assert!(!ignored("newword"));
            std::fs::write(dir.join("ignore.txt"), "restoredword\n").unwrap();
            poll_once(Some(last));
            assert!(ignored("restoredword"));

            std::fs::remove_dir_all(&dir).unwrap();
            if move_old {
                std::fs::remove_dir_all(&moved).unwrap();
            }
        }
    }
}

/// The lists users can review without finding their configuration folder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    Ignored,
    Learned,
    Abbreviations,
    Phrases,
}

impl RuleKind {
    pub const ALL: [Self; 4] = [
        Self::Ignored,
        Self::Learned,
        Self::Abbreviations,
        Self::Phrases,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Self::Ignored => "Ignored words",
            Self::Learned => "Learned exceptions",
            Self::Phrases => "Personal phrases",
            Self::Abbreviations => "Abbreviations",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Self::Ignored => "One word per line. Add a word to skip spelling fixes for it. Remove it to allow spelling fixes again.",
            Self::Learned => "Saved exceptions, one word per line. Undo no longer adds exceptions. Remove a word to allow correction, or add one to protect it.",
            Self::Phrases => "One English or Hebrew phrase per line, up to 64 characters. Type gmt and request completion for good morning team.",
            Self::Abbreviations => "One shortcut = expansion per line. Example: btw = by the way",
        }
    }
    fn file(self) -> &'static str {
        match self {
            Self::Ignored => "ignore.txt",
            Self::Learned => LEARNED_FILE,
            Self::Phrases => "phrases.txt",
            Self::Abbreviations => "abbrev.txt",
        }
    }
}

enum RulePage {
    List,
    Sample { draft: String },
    Review { draft: String },
}

pub struct RuleEditor {
    page: RulePage,
    pub kind: RuleKind,
    pub text: String,
    original: Option<String>,
}

fn read_rules(path: &std::path::Path) -> Result<Option<String>, String> {
    crate::settings::read_optional_user_text(path)
        .map_err(|e| format!("Could not read word rules: {e}"))
}

impl RuleEditor {
    pub fn open(kind: RuleKind) -> Result<Self, String> {
        let path = user_path(kind.file()).ok_or("No configuration directory")?;
        let original = read_rules(&path)?;
        let contents = original.as_deref().unwrap_or_default();
        if contents.contains('\0') {
            return Err("Word rules contain a NUL character. Remove it in a text editor before editing these rules here.".into());
        }
        let text = if kind == RuleKind::Learned {
            let mut words: Vec<_> = parse_learned(contents)
                .into_iter()
                .filter(|(_, count)| *count >= LEARNED_MIN)
                .map(|(word, _)| word)
                .collect();
            words.sort();
            words.join("\n")
        } else {
            contents.to_owned()
        };
        Ok(Self {
            page: RulePage::List,
            kind,
            text,
            original,
        })
    }

    pub fn title(&self) -> &'static str {
        match self.page {
            RulePage::List => self.kind.title(),
            RulePage::Sample { .. } => "Find phrases",
            RulePage::Review { .. } => "Review phrases",
        }
    }

    pub fn hint(&self) -> &'static str {
        match self.page {
            RulePage::List => self.kind.hint(),
            RulePage::Sample { .. } => "Paste a writing sample up to 64 KiB. ReCast looks for repeated English and Hebrew phrases locally and discards the sample after analysis.",
            RulePage::Review { .. } => "Delete unwanted phrases or edit the wording. Lines starting with # are skipped. Review your list before saving.",
        }
    }

    pub fn buttons(&self) -> &'static [&'static str] {
        match self.page {
            RulePage::List if self.kind == RuleKind::Phrases => {
                &["Save", "Cancel", "Find phrases…"]
            }
            RulePage::List => &["Save", "Cancel"],
            RulePage::Sample { .. } => &["Analyze", "Back to list"],
            RulePage::Review { .. } => &["Add to list", "Back to list"],
        }
    }

    /// Returns true only when the editor should close. Keep the unsaved
    /// list and its original file snapshot intact across both extra pages.
    pub fn act(&mut self, button: usize) -> Result<bool, String> {
        match (&self.page, button) {
            (RulePage::List, 0) => return self.save().map(|()| true),
            (RulePage::List, 2) if self.kind == RuleKind::Phrases => {
                phrases::personal_entries(&self.text)?;
                self.page = RulePage::Sample {
                    draft: std::mem::take(&mut self.text),
                };
            }
            (RulePage::Sample { draft }, 0) => {
                let review = discovery::find(&self.text, draft)?;
                if review.is_empty() {
                    return Err("No new repeated phrases found. Try a longer sample with a phrase used at least twice.".into());
                }
                self.text = review;
                self.page = RulePage::Review {
                    draft: draft.clone(),
                };
            }
            (RulePage::Review { draft }, 0) => {
                let mut merged = draft.clone();
                let newline = if draft.contains("\r\n") { "\r\n" } else { "\n" };
                let additions = phrases::personal_entries(&self.text)?;
                if additions.is_empty() {
                    return Err("Keep at least one phrase or choose Back to list.".into());
                }
                for phrase in additions {
                    if !merged.is_empty() && !merged.ends_with('\n') {
                        merged.push_str(newline);
                    }
                    merged.push_str(phrase);
                }
                phrases::personal_entries(&merged).map_err(|e| format!("Combined list: {e}"))?;
                self.text = merged;
                self.page = RulePage::List;
            }
            (RulePage::Sample { draft } | RulePage::Review { draft }, _) => {
                self.text = draft.clone();
                self.page = RulePage::List;
            }
            _ => return Ok(true),
        }
        Ok(false)
    }

    pub fn save(&mut self) -> Result<(), String> {
        if !matches!(self.page, RulePage::List) {
            return Err("Return to the phrase list before saving.".into());
        }
        // Validate before touching either disk or the live tables. Existing
        // file parsers remain forgiving of hand-written files.
        let phrase_index = (self.kind == RuleKind::Phrases)
            .then(|| phrases::parse(&self.text))
            .transpose()?;
        for (index, line) in self.text.lines().enumerate() {
            if line.contains('\0') {
                return Err(format!("Line {}: remove the NUL character", index + 1));
            }
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if self.kind == RuleKind::Abbreviations {
                abbreviation_parts(line)
                    .map_err(|reason| format!("Line {}: {reason}", index + 1))?;
            } else if self.kind != RuleKind::Phrases
                && line.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(format!("Line {}: enter one word without spaces", index + 1));
            }
        }
        let path = user_path(self.kind.file()).ok_or("No configuration directory")?;
        let _edit = crate::types::lock_forgiving(&RULE_EDITS);
        if read_rules(&path)? != self.original {
            return Err("These rules changed since opening. Copy your edits, then reopen the editor to review the latest rules.".into());
        }
        let previous = self.original.as_deref();
        let write = |text: &str| {
            crate::settings::write_if_current(&path, text, previous)
                .map_err(|e| format!("Could not save word rules: {e}"))
        };
        let text = match self.kind {
            RuleKind::Phrases => {
                write(&self.text)?;
                replace_rules(phrases::live(), phrase_index.unwrap());
                self.text.clone()
            }
            RuleKind::Ignored => {
                let old = parse_ignore_list(previous.unwrap_or_default());
                let words = parse_ignore_list(&self.text);
                write(&self.text)?;
                if let Ok(mut suppressed) = suppressed_words().lock() {
                    suppressed.retain(|word| !old.contains(word) || words.contains(word));
                }
                replace_rules(ignore_list(), words);
                self.text.clone()
            }
            RuleKind::Learned => {
                let words = parse_ignore_list(&self.text);
                let mut next_counts = parse_learned(previous.unwrap_or_default());
                next_counts.retain(|word, count| *count < LEARNED_MIN || words.contains(word));
                for word in &words {
                    let count = next_counts.entry(word.clone()).or_default();
                    *count = (*count).max(LEARNED_MIN);
                }
                let text = learned_text(&next_counts);
                write(&text)?;
                let mut counts = crate::types::lock_forgiving(learned_words());
                if let Ok(mut suppressed) = suppressed_words().lock() {
                    suppressed.retain(|word| {
                        !counts.contains_key(word) || next_counts.contains_key(word)
                    });
                }
                std::mem::swap(&mut *counts, &mut next_counts);
                text
            }
            RuleKind::Abbreviations => {
                let table = parse_abbreviations(&self.text);
                write(&self.text)?;
                replace_rules(abbreviations(), table);
                self.text.clone()
            }
        };
        self.original = Some(text);
        Ok(())
    }
}

#[cfg(test)]
mod rule_editor_tests {
    use super::*;

    #[test]
    fn reload_preserves_rules_on_read_errors_but_applies_deletions() {
        const CHILD: &str = "RECAST_RULE_RELOAD_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "complete::rule_editor_tests::reload_preserves_rules_on_read_errors_but_applies_deletions"])
                .env(CHILD, "1").output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let dir = config_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let ignore = dir.join("ignore.txt");
        let abbrev = dir.join("abbrev.txt");
        let learned_path = dir.join(LEARNED_FILE);
        std::fs::write(&ignore, "\u{feff}recieve\r\n").unwrap();
        std::fs::write(&abbrev, "\u{feff}btw = by the way\r\n").unwrap();
        std::fs::write(&learned_path, "\u{feff}recieve\t2\r\n").unwrap();
        reload_user_files();
        assert!(ignored("recieve"));
        assert!(learned("recieve"));
        assert_eq!(expand("btw").as_deref(), Some("by the way"));

        let stamps = poll_once(None);
        let mut editor = RuleEditor::open(RuleKind::Phrases).unwrap();
        editor.text = "good morning team\nיום הולדת נפלא".into();
        editor.save().unwrap();
        assert_eq!(phrases::personal_count(), 2);
        editor.text.push_str("\ninvalid");
        assert!(editor.save().unwrap_err().contains("Line 3"));
        let path = dir.join("phrases.txt");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "good morning team\nיום הולדת נפלא"
        );
        std::fs::write(&path, "broken").unwrap();
        assert!(try_reload_user_files().unwrap_err().contains("Line 1"));
        assert_eq!(phrases::personal_count(), 2);
        std::fs::remove_file(path).unwrap();
        try_reload_user_files().unwrap();
        assert_eq!(phrases::personal_count(), 0);
        let modified = std::fs::metadata(&ignore).unwrap().modified().unwrap();
        std::fs::write(&ignore, "recieve\nadditional\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&ignore)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        poll_once(Some(stamps));
        assert!(ignored("additional"));

        #[cfg(unix)]
        {
            let stamps = poll_once(None);
            let next_ignore = dir.join("ignore.new");
            std::fs::write(&next_ignore, "recieve\nstandalone\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&next_ignore)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            std::fs::rename(next_ignore, &ignore).unwrap();
            poll_once(Some(stamps));
            assert!(!ignored("additional") && ignored("standalone"));
        }

        let stamps = poll_once(None);
        std::fs::write(&learned_path, "recieve\t2\nhostname\t3\n").unwrap();
        poll_once(Some(stamps));
        assert!(learned("hostname"));
        suppress("recieve");

        for path in [&ignore, &abbrev, &learned_path, &dir.join("phrases.txt")] {
            std::fs::write(path, [0xff]).unwrap();
        }
        let error = try_reload_user_files().unwrap_err();
        for kind in RuleKind::ALL {
            assert!(error.contains(kind.file()), "{error}");
        }
        assert!(
            ignored("recieve"),
            "an unreadable file must retain word protections"
        );
        assert_eq!(expand("btw").as_deref(), Some("by the way"));
        assert!(learned("recieve"));

        std::fs::remove_file(dir.join("phrases.txt")).unwrap();
        std::fs::write(&ignore, "keybord\n").unwrap();
        let error = reload_rules(|name| {
            // Even a slow read must leave all live tables available to typing.
            assert!(RULE_EDITS.try_lock().is_err());
            assert!(ignore_list().try_lock().is_ok());
            assert!(abbreviations().try_lock().is_ok());
            assert!(learned_words().try_lock().is_ok());
            crate::settings::read_optional_user_text(&dir.join(name))
        })
        .unwrap_err();
        assert!(!error.contains("ignore.txt"), "{error}");
        assert!(error.contains("abbrev.txt") && error.contains(LEARNED_FILE));
        assert!(!ignored("recieve") && ignored("keybord"));
        assert!(learned("recieve"));
        assert_eq!(expand("btw").as_deref(), Some("by the way"));

        std::fs::write(&abbrev, "btw = back to work\n").unwrap();
        let error = try_reload_user_files().unwrap_err();
        assert!(error.contains(LEARNED_FILE) && !error.contains("abbrev.txt"));
        assert_eq!(expand("btw").as_deref(), Some("back to work"));
        assert!(learned("recieve"));

        std::fs::write(&learned_path, "keybord\t3\noldword\t1\n").unwrap();
        try_reload_user_files().unwrap();
        assert!(!ignored("recieve") && ignored("keybord"));
        assert!(!learned("recieve") && learned("keybord") && !learned("oldword"));
        assert!(suppressed("recieve"));
        assert_eq!(expand("btw").as_deref(), Some("back to work"));
        #[cfg(unix)]
        {
            std::fs::remove_file(&ignore).unwrap();
            std::os::unix::fs::symlink(dir.join("missing-ignore.txt"), &ignore).unwrap();
            let stamps = poll_once(None);
            assert!(
                ignored("keybord"),
                "a missing symlink target is a read error"
            );
            assert!(RuleEditor::open(RuleKind::Ignored).is_err());
            std::fs::remove_file(&ignore).unwrap();
            poll_once(Some(stamps));
            assert!(
                !ignored("keybord"),
                "deleting the dangling link clears its rules"
            );
        }
        #[cfg(not(unix))]
        std::fs::remove_file(ignore).unwrap();
        std::fs::remove_file(abbrev).unwrap();
        std::fs::remove_file(learned_path).unwrap();
        reload_user_files();
        assert!(!ignored("keybord"));
        assert!(!learned("keybord"));
        assert_eq!(expand("btw"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_ignore_is_reversible_and_failed_saves_leave_live_rules_unchanged() {
        const CHILD: &str = "RECAST_HISTORY_IGNORE_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "complete::rule_editor_tests::history_ignore_is_reversible_and_failed_saves_leave_live_rules_unchanged"])
                .env(CHILD, "1").output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let mut editor = RuleEditor::open(RuleKind::Ignored).unwrap();
        editor.text = "# Names\nSupino\nשלום".into();
        editor.save().unwrap();
        assert!(ignored(" Supino "));
        set_word_ignored("HOSTNAME", true).unwrap();
        set_word_ignored("Hostname", true).unwrap();
        assert_eq!(
            read_user_file("ignore.txt"),
            "# Names\nSupino\nשלום\nhostname\n"
        );
        suppress("supino");
        resume_word("SUPINO");
        assert!(ignored("supino") && !suppressed("supino"));
        suppress("supino");
        set_word_ignored("SUPINO", false).unwrap();
        assert!(!ignored("Supino") && !suppressed("supino"));
        assert!(ignored("שלום") && ignored("HOSTNAME"));
        assert_eq!(read_user_file("ignore.txt"), "# Names\nשלום\nhostname\n");
        set_word_ignored("hostname", false).unwrap();
        assert!(!ignored("hostname"));
        let before = read_user_file("ignore.txt");
        for invalid in ["", "two words", "#comment", "one\ntwo"] {
            assert!(set_word_ignored(invalid, true).is_err());
        }
        assert_eq!(read_user_file("ignore.txt"), before);
        let temp = user_path("ignore.txt")
            .unwrap()
            .with_extension(format!("{}.tmp", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        assert!(set_word_ignored("hostname", true).is_err());
        assert!(!ignored("hostname"));
        assert!(set_word_ignored("שלום", false).is_err());
        assert!(ignored("שלום"));
        assert_eq!(read_user_file("ignore.txt"), before);
        std::fs::remove_dir_all(config_dir().unwrap()).unwrap();
    }

    #[test]
    fn rules_save_apply_validate_and_preserve_concurrent_edits() {
        // Rule tables are process-global; keep these edits out of other tests.
        const CHILD: &str = "RECAST_RULE_EDITOR_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "complete::rule_editor_tests::rules_save_apply_validate_and_preserve_concurrent_edits"])
                .env(CHILD, "1").output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let mut editor = RuleEditor::open(RuleKind::Ignored).unwrap();
        editor.text = "# Names\nSupino\nשלום\n".into();
        editor.save().unwrap();
        assert!(ignored("supino") && ignored("שלום"));
        suppress("supino");
        editor.text = "# Names\nשלום\n".into();
        editor.save().unwrap();
        assert!(!ignored("supino") && !suppressed("supino"));
        assert_eq!(read_user_file("ignore.txt"), editor.text);
        editor.text = "two words".into();
        assert!(editor.save().unwrap_err().contains("Line 1"));
        assert!(ignored("שלום"));

        let path = user_path("abbrev.txt").unwrap();
        std::fs::write(&path, "# broken\0comment\nkeep = this rule\n").unwrap();
        assert!(RuleEditor::open(RuleKind::Abbreviations).is_err());
        std::fs::remove_file(&path).unwrap();
        let mut editor = RuleEditor::open(RuleKind::Abbreviations).unwrap();
        editor.text = "# broken\0comment".into();
        assert!(editor.save().is_err());
        assert!(!path.exists());
        std::fs::write(&path, "").unwrap();
        editor.text = "new = value".into();
        assert!(editor.save().unwrap_err().contains("changed since opening"));
        assert!(std::fs::read(&path).unwrap().is_empty());
        let mut editor = RuleEditor::open(RuleKind::Abbreviations).unwrap();
        editor.text =
            "btw = by the way\nshalom = שלום עולם\nsig\tname = title\ncode = x\ty\n".into();
        editor.save().unwrap();
        assert_eq!(abbreviation("code").as_deref(), Some("x\ty"));
        let saved = editor.text.clone();
        editor.text.push_str("bad = x\u{2028}y\n");
        assert!(editor.save().unwrap_err().contains("Line 5"));
        assert_eq!(read_user_file("abbrev.txt"), saved);
        editor.text = saved;
        assert_eq!(abbreviation("btw").as_deref(), Some("by the way"));
        assert_eq!(abbreviation("shalom").as_deref(), Some("שלום עולם"));
        assert_eq!(abbreviation("sig").as_deref(), Some("name = title"));
        editor.text.push_str(
            "zzpunct = fallback\nzzpunct. = exact\n++ = plus\n(++) = pair\nnode = node.js\na=b\tequals key\n",
        );
        editor.save().unwrap();
        use crate::dictionary::{all_completion_candidates, Dict};
        use crate::types::Language;
        for (typed, expected) in [
            ("a=b", "equals key"),
            ("zzpunct", "fallback"),
            ("hellozzpunct", "hellozzpunct"),
        ] {
            assert_eq!(
                crate::explain::preview(typed, Language::English, None)
                    .unwrap()
                    .0,
                expected
            );
        }
        for (typed, expected) in [
            ("a=b", "equals key"),
            ("zzpunct.!", "exact!"),
            ("(++)", "pair"),
            ("[zzpunct.!]", "[exact!]"),
            ("'zzpunct.'!", "'exact'!"),
            ("('zzpunct.')?!", "('exact')?!"),
        ] {
            let keys: Vec<_> = typed.chars().collect();
            assert_eq!(
                all_completion_candidates(
                    &keys,
                    Some,
                    |_| false,
                    Dict::new(""),
                    Some(Language::English),
                    None
                ),
                [expected],
                "{typed}"
            );
        }
        set_word_ignored("node.js", true).unwrap();
        assert_eq!(
            all_completion_candidates(
                &['n', 'o', 'd', 'e', '.'],
                Some,
                |_| false,
                Dict::new(""),
                Some(Language::English),
                None,
            ),
            ["node.js.", "node.js"],
        );
        for word in ["zzbrand", "zzbrand!"] {
            set_word_ignored(word, true).unwrap();
        }
        for (typed, expected) in [
            ("zzbra!", Some("zzbrand!")),
            ("zzbra!!", Some("zzbrand!!")),
            ("(zzbra!)", Some("(zzbrand!)")),
            ("zzbrand!", None),
        ] {
            let keys: Vec<_> = typed.chars().collect();
            assert_eq!(
                all_completion_candidates(
                    &keys,
                    Some,
                    |_| false,
                    Dict::new(""),
                    Some(Language::English),
                    None,
                ),
                expected.into_iter().collect::<Vec<_>>(),
                "{typed}",
            );
        }
        editor.text = "broken line".into();
        assert!(editor.save().is_err());
        assert_eq!(abbreviation("btw").as_deref(), Some("by the way"));
        editor.text.clear();
        editor.save().unwrap();
        assert!(abbreviation("btw").is_none());
        std::fs::write(user_path("abbrev.txt").unwrap(), "omw = on my way\n").unwrap();
        editor.text = "brb = be right back".into();
        assert!(editor.save().unwrap_err().contains("changed since opening"));
        assert_eq!(read_user_file("abbrev.txt"), "omw = on my way\n");

        suppress("recieve");
        seed_legacy_undo("recieve");
        seed_legacy_undo("recieve");
        suppress("keyboad");
        seed_legacy_undo("keyboad");
        let mut editor = RuleEditor::open(RuleKind::Learned).unwrap();
        assert_eq!(editor.text, "recieve");
        editor.text = "Supino".into();
        editor.save().unwrap();
        assert!(!learned("recieve") && !suppressed("recieve"));
        assert!(learned("supino"));
        assert_eq!(
            parse_learned(&read_user_file(LEARNED_FILE)).get("keyboad"),
            Some(&1)
        );
        // A delayed undo must not reintroduce a removed exception.
        seed_legacy_undo("recieve");
        assert!(!learned("recieve"));
        let mut editor = RuleEditor::open(RuleKind::Learned).unwrap();
        seed_legacy_undo("keyboad");
        editor.text.clear();
        assert!(editor.save().unwrap_err().contains("changed since opening"));
        assert!(learned("keyboad"));

        // Protect the text seen by the user from spelling in either layout.
        let preview = |word| {
            crate::explain::preview(word, Language::Hebrew, None)
                .unwrap()
                .0
        };
        let typo = "רקבןקהק";
        let exact = "רקבקןהק";
        assert_eq!(preview(typo), "receive");
        set_word_ignored(typo, true).unwrap();
        assert_eq!(preview(typo), typo);
        set_word_ignored(typo, false).unwrap();
        set_word_ignored(exact, true).unwrap();
        assert_eq!(
            preview(exact),
            "receive",
            "plain layout correction remains eligible"
        );
        let mut editor = RuleEditor::open(RuleKind::Learned).unwrap();
        editor.text.push_str(&format!("\n{typo}"));
        editor.save().unwrap();
        assert_eq!(preview(typo), typo);

        // A failed write must leave the live table unchanged.
        let mut editor = RuleEditor::open(RuleKind::Ignored).unwrap();
        let temp = user_path("ignore.txt")
            .unwrap()
            .with_extension(format!("{}.tmp", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        editor.text.clear();
        assert!(editor.save().is_err());
        assert!(ignored("שלום"));
        std::fs::remove_dir(temp).unwrap();
        #[cfg(unix)]
        {
            let path = user_path("ignore.txt").unwrap();
            let target = user_path("managed-ignore.txt").unwrap();
            std::fs::rename(&path, &target).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(editor.save().unwrap_err().contains("symlink"));
            assert!(ignored("שלום"));
        }
        std::fs::remove_dir_all(config_dir().unwrap()).unwrap();
    }
}
