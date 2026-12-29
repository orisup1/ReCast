//! Conservative Hebrew spelling with stricter confidence for automatic rewrites.

use super::morphology::{feminine_plural_base, possessive_plural};
use crate::complete::{PhraseContext, MAX_CANDIDATES};
use crate::config::Config;
use crate::dictionary::{hebrew_stem, ranked_hebrew_stem, Dict, Freq};
use crate::types::Abstain;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Clone, Copy)]
enum Request {
    Automatic,
    Completion,
    Correction,
}

const MIN_SCORE_GAP: f32 = 20.0;
const STEM_INFERENCE_COST: u32 = 12;
const FINAL_FORM_COST: u32 = 30;
const FINAL_FORM_TRANSPOSE_MIN_LEN: usize = 5;
const STANDARD_RANK_LIMIT: u32 = 30_000;
const TWO_EDIT_MIN_LEN: usize = 6;
const TWO_EDIT_BUDGET: u32 = 180;

fn two_edit_rank_limit(max_rank: u32) -> u32 {
    max_rank.min(20_000) / 2
}

struct RankedCandidate {
    evidence: super::Candidate,
    stem: Option<String>,
    context_discount: f32,
    learned_discount: f32,
    mechanical_discount: f32,
    edits: u8,
}

#[derive(Default)]
struct SearchResult {
    candidates: Vec<RankedCandidate>,
    rejected_rank: Vec<(String, u32, u32)>,
    protection: Option<&'static str>,
}

/// Search Unicode-letter edits, including transpositions. Long plain stems can
/// recover two cheap slips when enabled; prefix forms require a ranked stem.
pub(crate) fn suggestions(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
) -> Vec<String> {
    ranked_candidates(
        word,
        dict,
        freq,
        context,
        Request::Completion,
        &Config::global(),
    )
    .into_iter()
    .take(MAX_CANDIDATES)
    .map(|(word, _)| word)
    .collect()
}

/// Explicit correction reconsiders real and short words independently of
/// automatic spelling settings, including bounded two-edit repairs of long stems.
pub(crate) fn correction_suggestions(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
) -> Vec<String> {
    ranked_candidates(
        word,
        dict,
        freq,
        context,
        Request::Correction,
        &Config::global(),
    )
    .into_iter()
    .map(|(word, _)| word)
    .collect()
}

/// Automatic repairs require a clear score lead; ambiguous offers remain manual.
/// Bound phrase influence so context cannot manufacture a confident correction.
#[cfg(test)]
pub(crate) fn correct(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
) -> Option<String> {
    assess(word, dict, freq, context).correction
}

#[cfg(test)]
pub(crate) fn assess(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
) -> super::Assessment {
    assess_for_visible(word, word, dict, freq, context)
}

/// Preserve contextual evidence for the literal source when this Hebrew
/// reading comes from keys typed under another layout.
pub(crate) fn assess_for_visible(
    word: &str,
    visible: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
) -> super::Assessment {
    assess_with_visible(word, visible, dict, freq, context, &Config::global())
}

#[cfg(test)]
fn assess_with(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
    config: &Config,
) -> super::Assessment {
    assess_with_visible(word, word, dict, freq, context, config)
}

fn assess_with_visible(
    word: &str,
    visible: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
    config: &Config,
) -> super::Assessment {
    let result = search(word, dict, freq, context, Request::Automatic, config);
    if let Some(reason) = result.protection {
        return super::Assessment::unchanged(reason);
    }
    let mut details = format!(
        "Hebrew spelling candidates (lower score is better; scores are not confidence percentages):\nSingle edits: configured maximum frequency rank {}. Costlier edits are limited to rank {}.",
        config.spell_max_rank,
        config.spell_max_rank.min(STANDARD_RANK_LIMIT)
    );
    if config.spell_max_dist >= 2 {
        details.push_str(&format!(
            "\nTwo-edit stem search: at least {TWO_EDIT_MIN_LEN} letters with the first two intact, cost at most {TWO_EDIT_BUDGET}, and stem rank at most {}. A transposition plus a final-letter repair requires at least {FINAL_FORM_TRANSPOSE_MIN_LEN} letters and rank at most {}.",
            two_edit_rank_limit(config.spell_max_rank),
            config.spell_max_rank.min(STANDARD_RANK_LIMIT)
        ));
    } else {
        details.push_str("\nTwo-edit repairs are disabled by the edit-distance limit.");
    }
    for (text, rank, cost) in &result.rejected_rank {
        details.push_str(&format!(
            "\nRejected by frequency-rank gate: {text}: frequency rank {rank}, edit cost {cost}."
        ));
    }
    let Some(best) = result.candidates.first() else {
        details.push_str(
            "\nNo Hebrew candidate passed the dictionary, final-letter, and frequency-rank gates.",
        );
        let mut assessment = super::Assessment::unchanged(&details);
        assessment.abstain = Some(Abstain {
            tag: "hebrew_no_candidate",
            lead: None,
        });
        return assessment;
    };
    for candidate in result.candidates.iter().take(2) {
        let evidence = &candidate.evidence;
        details.push_str(&format!(
            "\n  {}: score {:.2}, edit cost {}, {} rank {}; context discount {:.2}; learned edit discount {:.2}; repeated key or final form discount {:.2}.",
            evidence.text, evidence.score, evidence.cost, if candidate.stem.is_some() { "inferred" } else { "frequency" }, evidence.rank, candidate.context_discount, candidate.learned_discount, candidate.mechanical_discount
        ));
        if let Some(stem) = &candidate.stem {
            details.push_str(&format!(
                "\n  Inflection inference reused ranked dictionary stem {stem:?}; cost surcharge {STEM_INFERENCE_COST}."
            ));
        }
    }
    let minimum_gap = crate::intent::threshold("hebrew", MIN_SCORE_GAP);
    let clear_gap = result
        .candidates
        .get(1)
        .is_none_or(|second| second.evidence.score - best.evidence.score >= minimum_gap);
    if let Some(second) = result.candidates.get(1) {
        details.push_str(&format!(
            "\nScore gap: {:.2}; required minimum: {minimum_gap:.2}.",
            second.evidence.score - best.evidence.score
        ));
    }
    // An unranked but valid word beneath a repeated key is another plausible
    // original. Do not let a frequent neighbor substitute for that uncertainty.
    let repeat = unranked_repeat_base(word, &best.evidence.text, dict, freq);
    let collapse = repeat
        && result.candidates.len() == 1
        && best.edits == 2
        && best.stem.is_none()
        && internal_triple_collapse(word, &best.evidence.text);
    if collapse {
        details.push_str(
            "\nThe sole ranked candidate collapses an internal triple repeat to one letter.",
        );
    }
    let keep_cost = if repeat && !collapse {
        super::COST_DOUBLE
    } else if best.edits == 2 && word.chars().count() >= TWO_EDIT_MIN_LEN {
        TWO_EDIT_BUDGET
    } else {
        super::COST_EDIT
    };
    let keep_score = super::score(
        keep_cost,
        config.spell_max_rank.min(super::KEEP_ORIGINAL_MAX_RANK),
        word,
    ) - context.map_or(0.0, |context| context.automatic_discount(visible));
    details.push_str(&format!(
        "\nKeep original: score {keep_score:.2}; replacement lead {:.2}; required minimum: {minimum_gap:.2}.", keep_score - best.evidence.score
    ));
    let mut scores = vec![keep_score, best.evidence.score];
    if let Some(second) = result.candidates.get(1) {
        scores.push(second.evidence.score);
    }
    let accepted = crate::intent::select(&scores, minimum_gap) == Some(1);
    let lead = crate::intent::normalized_lead(&scores, 1, minimum_gap);
    details.push_str(if accepted {
        "\nAccepted the best Hebrew spelling candidate."
    } else if !clear_gap {
        "\nLeft unchanged: the leading Hebrew candidates are too close in score."
    } else {
        "\nLeft unchanged: the Hebrew candidate did not overcome keeping the original token."
    });
    super::Assessment {
        correction: accepted.then(|| best.evidence.text.clone()),
        details,
        best: Some(best.evidence.clone()),
        lead,
        abstain: (!accepted).then_some(Abstain {
            tag: if clear_gap {
                "hebrew_keep_original"
            } else {
                "hebrew_candidate_gap"
            },
            lead: Some(lead),
        }),
    }
}

/// An internal run of exactly three vowel letters can be two extra
/// keystrokes. Require an otherwise identical long word and a single
/// repeated run. A final run may be deliberate emphasis.
fn internal_triple_collapse(word: &str, proposed: &str) -> bool {
    let letters: Vec<_> = word.chars().collect();
    if letters.len() < 8 {
        return false;
    }
    let mut repeats = letters.windows(2).enumerate().filter(|(_, w)| w[0] == w[1]);
    let Some((i, pair)) = repeats.next() else {
        return false;
    };
    i > 0
        && i + 3 < letters.len()
        && matches!(pair[0], 'י' | 'ו')
        && repeats.next().is_some_and(|(j, _)| j == i + 1)
        && repeats.next().is_none()
        && letters[..i]
            .iter()
            .chain(&letters[i + 2..])
            .copied()
            .eq(proposed.chars())
}

fn unranked_repeat_base(word: &str, proposed: &str, dict: Dict, freq: Freq) -> bool {
    let letters: Vec<_> = word.chars().collect();
    letters.windows(2).enumerate().any(|(index, pair)| {
        if pair[0] != pair[1] {
            return false;
        }
        let base: String = letters[..index]
            .iter()
            .chain(&letters[index + 1..])
            .collect();
        (dict.contains(&base) || hebrew_stem(&base, dict).is_some())
            && freq.rank(&base).is_none()
            && ranked_hebrew_stem(&base, dict, freq, 1).is_none()
            && (base != proposed
                || (possessive_plural(&base, dict, freq).is_none()
                    && feminine_plural_base(&base, dict, freq).is_none()))
    })
}

fn ranked_candidates(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
    request: Request,
    config: &Config,
) -> Vec<(String, f32)> {
    search(word, dict, freq, context, request, config)
        .candidates
        .into_iter()
        .map(|candidate| (candidate.evidence.text, candidate.evidence.score))
        .collect()
}

fn search(
    word: &str,
    dict: Dict,
    freq: Freq,
    context: Option<&PhraseContext>,
    request: Request,
    config: &Config,
) -> SearchResult {
    let mut result = SearchResult::default();
    let automatic = matches!(request, Request::Automatic);
    let explicit = matches!(request, Request::Correction);
    let Some(letters) = spelling_letters(word, !automatic) else {
        result.protection = Some("Hebrew spelling requires Hebrew letters; automatic repairs protect attached marks, quotes, and internal punctuation.");
        return result;
    };
    let plain: String = letters.iter().map(|(letter, _)| letter).collect();
    let min_len = if explicit {
        2
    } else {
        config.spell_min_len.max(if automatic { 4 } else { 3 })
    };
    if !explicit && !config.automatic_spelling_enabled() {
        result.protection =
            Some("Hebrew spelling is disabled by the spelling setting or edit-distance limit.");
        return result;
    }
    let max_len = if explicit {
        crate::types::MAX_WORD_KEYS
    } else {
        24
    };
    let word_len = word.chars().count();
    if letters.len() < min_len || word_len > max_len {
        result.protection = Some("The word is outside the Hebrew spelling length limits (at most 24 characters automatically, or the tracked word limit for explicit correction).");
        return result;
    }
    if !explicit
        && (dict.contains(word) || dict.contains(&plain) || hebrew_stem(&plain, dict).is_some())
    {
        result.protection = Some("Protected Hebrew dictionary word or recognized prefix form.");
        return result;
    }
    if !explicit
        && (crate::complete::ignored(word)
            || crate::complete::learned(word)
            || crate::complete::suppressed(word))
    {
        result.protection = Some("Protected Hebrew word: saved word rule or undo exception.");
        return result;
    }
    let mut candidates = HashMap::<String, RankedCandidate>::new();
    let typo_counts = crate::personal::hebrew_typo_counts();
    // Every edit preserves all attached marks. Reuse the lookup string for the
    // hundreds of one-letter variants, allocating a display word only on a hit.
    let decorations = word_len - letters.len();
    let mut text = String::with_capacity(plain.len() + 2);
    let mut consider = |candidate: &[(char, String)], cost: u32, edits: u8| {
        if candidate.len() + decorations > max_len || !valid_finals(candidate) {
            return;
        }
        text.clear();
        text.extend(candidate.iter().map(|(letter, _)| *letter));
        if text == plain {
            return;
        }
        let known = dict.contains(&text);
        let direct_rank = known.then(|| freq.rank(&text)).flatten();
        let stem = if direct_rank.is_some() {
            None
        } else {
            ranked_hebrew_stem(&text, dict, freq, 1)
                .map(|(stem, rank)| (stem.to_owned(), rank))
                .or_else(|| {
                    if edits == 1
                        && cost == super::COST_DOUBLE
                        && candidate.len() + 1 == letters.len()
                    {
                        feminine_plural_base(&text, dict, freq)
                            .or_else(|| possessive_plural(&text, dict, freq))
                    } else if edits == 1 && cost <= super::COST_TRANSPOSE {
                        possessive_plural(&text, dict, freq)
                    } else {
                        None
                    }
                })
        };
        let Some(rank) = direct_rank
            .or_else(|| stem.as_ref().map(|(_, rank)| *rank))
            .or_else(|| {
                (explicit && (known || hebrew_stem(&text, dict).is_some())).then_some(100_000)
            })
        else {
            return;
        };
        let max_rank = if explicit {
            u32::MAX
        } else if automatic && cost <= super::COST_ADJACENT_DIAG {
            config.spell_max_rank
        } else {
            config.spell_max_rank.min(STANDARD_RANK_LIMIT)
        };
        if rank > max_rank {
            if !result.rejected_rank.iter().any(|(word, ..)| word == &text) {
                result.rejected_rank.push((text.clone(), rank, cost));
                result
                    .rejected_rank
                    .sort_by(|a, b| (a.1, a.2, &a.0).cmp(&(b.1, b.2, &b.0)));
                result.rejected_rank.truncate(3);
            }
            return;
        }
        let discount = context.map_or(0.0, |context| {
            if automatic {
                context.automatic_discount(&text)
            } else {
                20.0 * context.offer_boost(&text).ln() as f32
            }
        });
        // A directly attested word recovered by releasing a repeated
        // key or fixing a final form retains every other letter. Prefer
        // that evidence over a different root. Apply after the rank
        // gates so the discount cannot admit a previously ineligible edit.
        let mechanical = automatic
            && direct_rank.is_some()
            && letters.len() >= 5
            && ((edits == 1 && cost == FINAL_FORM_COST)
                || (cost == super::COST_DOUBLE && candidate.len() + 1 == letters.len())
                || (edits == 2
                    && cost == super::COST_DOUBLE + FINAL_FORM_COST
                    && candidate.len() + 1 == letters.len()
                    && !valid_finals(&letters)));
        let cost = if stem.is_some() {
            cost + STEM_INFERENCE_COST
        } else {
            cost
        };
        let learned_discount = if typo_counts == [0; 3] {
            0.0
        } else {
            super::class_discount(typo_class(&plain, &text), typo_counts)
        };
        // Half a margin cannot resolve a tie by itself.
        let mechanical_discount = if mechanical { MIN_SCORE_GAP / 2.0 } else { 0.0 };
        let score =
            super::score(cost, rank, &text) - discount - learned_discount - mechanical_discount;
        let visible = if decorations == 0 {
            text.clone()
        } else {
            let mut visible = String::with_capacity(word.len() + 2);
            for (letter, marks) in candidate {
                visible.push(*letter);
                visible.push_str(marks);
            }
            visible
        };
        let candidate = RankedCandidate {
            evidence: super::Candidate {
                text: visible.clone(),
                score,
                cost,
                rank,
            },
            stem: stem.map(|(stem, _)| stem),
            context_discount: discount,
            learned_discount,
            mechanical_discount,
            edits,
        };
        if candidates
            .get(&visible)
            .is_none_or(|old| score < old.evidence.score)
        {
            candidates.insert(visible, candidate);
        }
    };
    let mut replaced = letters.clone();
    for index in 0..letters.len() {
        // Never delete an attached mark or quote along with its letter.
        if letters[index].1.is_empty() {
            let mut deleted = letters.clone();
            deleted.remove(index);
            let mut cost = deletion_cost(&letters, index);
            // As in English, an exact word plus one stray terminal key is
            // a plausible slip. Keep the discount out of two-edit search.
            if index == deleted.len() && deleted.len() >= min_len.max(4) {
                cost = cost.min(super::COST_STRAY_KEY);
            }
            consider(&deleted, cost, 1);
        }
        for letter in 'א'..='ת' {
            if letter == letters[index].0 {
                continue;
            }
            replaced[index].0 = letter;
            consider(&replaced, substitution_cost(letters[index].0, letter), 1);
        }
        replaced[index].0 = letters[index].0;
        if index + 1 < letters.len() {
            let mut swapped = letters.clone();
            swapped.swap(index, index + 1);
            consider(&swapped, super::COST_TRANSPOSE, 1);
            // A swap at the end can put a final letter inside the word.
            if (explicit || config.spell_max_dist >= 2)
                && letters.len() >= FINAL_FORM_TRANSPOSE_MIN_LEN
            {
                if index + 2 == letters.len() && medial(swapped[index].0) != swapped[index].0 {
                    let mut repaired = swapped.clone();
                    repaired[index].0 = medial(repaired[index].0);
                    consider(&repaired, super::COST_TRANSPOSE + FINAL_FORM_COST, 2);
                }
                // A letter at the end can also need its final form.
                let last = swapped.last_mut().unwrap();
                let final_letter = match last.0 {
                    'כ' => 'ך',
                    'מ' => 'ם',
                    'נ' => 'ן',
                    'פ' => 'ף',
                    'צ' => 'ץ',
                    other => other,
                };
                if last.0 != final_letter {
                    last.0 = final_letter;
                    consider(&swapped, super::COST_TRANSPOSE + FINAL_FORM_COST, 2);
                }
            }
        }
    }
    // Move one empty slot along the word. The attached marks travel with
    // their original letters, even when inserting next to a decorated letter.
    let mut inserted = replaced;
    inserted.insert(0, ('א', String::new()));
    for index in 0..=letters.len() {
        if index > 0 {
            inserted.swap(index - 1, index);
        }
        for letter in 'א'..='ת' {
            inserted[index].0 = letter;
            let repeated = index.checked_sub(1).is_some_and(|i| letters[i].0 == letter)
                || letters.get(index).is_some_and(|next| next.0 == letter);
            consider(
                &inserted,
                if repeated {
                    super::COST_DOUBLE
                } else {
                    vowel_cost(letter)
                },
                1,
            );
        }
    }
    if (explicit || config.spell_max_dist >= 2) && letters.iter().all(|(_, marks)| marks.is_empty())
    {
        search_two_edits(
            &plain,
            dict,
            freq,
            config.spell_max_rank,
            explicit,
            |text, cost| {
                inserted.clear();
                inserted.extend(text.chars().map(|letter| (letter, String::new())));
                consider(&inserted, cost, 2);
            },
        );
    }
    result.candidates = candidates.into_values().collect();
    result.candidates.sort_by(|a, b| {
        a.evidence
            .score
            .total_cmp(&b.evidence.score)
            .then_with(|| a.evidence.text.cmp(&b.evidence.text))
    });
    result
}

/// Scan narrow frequency runs rather than expanding a quadratic ring of
/// generated strings. Inferred prefixes do not count toward the stem length.
fn search_two_edits(
    word: &str,
    dict: Dict,
    freq: Freq,
    max_rank: u32,
    explicit: bool,
    mut consider: impl FnMut(String, u32),
) {
    let max_rank = two_edit_rank_limit(max_rank);
    for (prefix, stem) in
        std::iter::once(("", word)).chain(crate::dictionary::hebrew_prefix_splits(word))
    {
        let typed: Vec<_> = stem.chars().map(|letter| (letter, String::new())).collect();
        if typed.len() < TWO_EDIT_MIN_LEN {
            continue;
        }
        let anchor: String = typed.iter().take(2).map(|(letter, _)| letter).collect();
        let limit = if explicit {
            crate::types::MAX_WORD_KEYS
        } else {
            24
        };
        let stem_limit = limit.saturating_sub(prefix.chars().count());
        // Each insertion, deletion, substitution or adjacent swap leaves at
        // most one unmatched letter on either side. Bound both counts using
        // the same bit-parallel subsequence calculation as English spelling.
        const { assert!(crate::types::MAX_WORD_KEYS <= 64) }
        let mut positions = [0u64; 27];
        for (i, &(letter, _)) in typed.iter().enumerate() {
            positions[(letter as u32 - 'א' as u32) as usize] |= 1 << i;
        }
        let mut intended = Vec::with_capacity(typed.len() + 2);
        let mut visit = |candidate: &str| {
            let len = candidate.chars().count();
            if len < TWO_EDIT_MIN_LEN || len > stem_limit || len.abs_diff(typed.len()) > 2 {
                return;
            }
            // The dictionaries also contain quoted and pointed entries.
            // This channel only aligns plain letters. In particular, keyboard
            // geometry cannot be indexed by a punctuation or combining mark.
            let mut row = 0;
            for letter in candidate.chars() {
                if !('א'..='ת').contains(&letter) {
                    return;
                }
                row =
                    super::subsequence_step(row, positions[(letter as u32 - 'א' as u32) as usize]);
            }
            if len.max(typed.len()) > row.count_ones() as usize + 2
                || (!explicit && !dict.contains(candidate))
            {
                return;
            }
            intended.clear();
            intended.extend(candidate.chars());
            if let Some(cost) = two_edit_cost(&typed, &intended) {
                consider(format!("{prefix}{candidate}"), cost);
            }
        };
        if explicit {
            // Dictionary traversal already guarantees membership. Explicit
            // requests have no rank cutoff, and hits are ranked by consider.
            dict.for_each_with_prefix(&anchor, visit);
        } else {
            freq.for_each_with_prefix(&anchor, |candidate, rank| {
                if rank <= max_rank {
                    visit(candidate);
                }
            });
        }
    }
}

/// Weighted alignment with exactly two edit events. Tracking the event count
/// prevents three cheap repetitions or final-letter repairs from slipping in.
fn two_edit_cost(typed: &[(char, String)], intended: &[char]) -> Option<u32> {
    let (n, m) = (typed.len(), intended.len());
    if n > crate::types::MAX_WORD_KEYS || m > crate::types::MAX_WORD_KEYS || n.abs_diff(m) > 2 {
        return None;
    }
    let mut costs = vec![[u32::MAX; 3]; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    costs[at(0, 0)][0] = 0;
    for i in 0..=n {
        for j in i.saturating_sub(2)..=m.min(i + 2) {
            for edits in 0..=2 {
                let cost = costs[at(i, j)][edits];
                if cost > TWO_EDIT_BUDGET {
                    continue;
                }
                if i < n && j < m {
                    let changed = usize::from(typed[i].0 != intended[j]);
                    if edits + changed <= 2 {
                        let next = &mut costs[at(i + 1, j + 1)][edits + changed];
                        *next = (*next).min(
                            cost + if changed == 0 {
                                0
                            } else {
                                substitution_cost(typed[i].0, intended[j])
                            },
                        );
                    }
                }
                if edits == 2 {
                    continue;
                }
                if i < n {
                    let next = &mut costs[at(i + 1, j)][edits + 1];
                    *next = (*next).min(cost + deletion_cost(typed, i));
                }
                if j < m {
                    let repeated = j.checked_sub(1).is_some_and(|k| intended[k] == intended[j])
                        || intended.get(j + 1) == Some(&intended[j]);
                    let next = &mut costs[at(i, j + 1)][edits + 1];
                    *next = (*next).min(
                        cost + if repeated {
                            super::COST_DOUBLE
                        } else {
                            vowel_cost(intended[j])
                        },
                    );
                }
                if i + 1 < n
                    && j + 1 < m
                    && typed[i].0 == intended[j + 1]
                    && typed[i + 1].0 == intended[j]
                {
                    let next = &mut costs[at(i + 2, j + 2)][edits + 1];
                    *next = (*next).min(cost + super::COST_TRANSPOSE);
                }
            }
        }
    }
    (costs[at(n, m)][2] <= TWO_EDIT_BUDGET).then_some(costs[at(n, m)][2])
}

fn deletion_cost(letters: &[(char, String)], index: usize) -> u32 {
    let letter = letters[index].0;
    let neighbors = index
        .checked_sub(1)
        .into_iter()
        .chain((index + 1 < letters.len()).then_some(index + 1));
    if neighbors.clone().any(|i| letters[i].0 == letter) {
        super::COST_DOUBLE
    } else if neighbors
        .into_iter()
        .any(|i| substitution_cost(letter, letters[i].0) <= super::COST_ADJACENT_DIAG)
    {
        vowel_cost(letter).min(super::COST_STRAY_KEY)
    } else {
        vowel_cost(letter)
    }
}

/// Only exact one-edit pairs train the channel. Marks, mixed scripts, and
/// multi-edit corrections cannot supply reliable keyboard-class evidence.
pub(crate) fn typo_class(typed: &str, corrected: &str) -> Option<usize> {
    if typed.is_empty()
        || corrected.is_empty()
        || !typed
            .chars()
            .chain(corrected.chars())
            .all(|c| ('א'..='ת').contains(&c))
    {
        return None;
    }
    // A single edit must explain the first differing letter and leave
    // identical suffixes. Compare borrowed UTF-8 slices, including final forms.
    let (mut a, mut b) = (typed.chars(), corrected.chars());
    loop {
        let (left, right) = (a.as_str(), b.as_str());
        let (x, y) = (a.next(), b.next());
        if x == y {
            x?;
            continue;
        }
        if a.as_str() == right || b.as_str() == left {
            return Some(2);
        }
        let (x, y) = (x?, y?);
        if a.as_str() == b.as_str() {
            return (medial(x) != medial(y)
                && substitution_cost(x, y) <= super::COST_ADJACENT_DIAG)
                .then_some(1);
        }
        return (a.next() == Some(y) && b.next() == Some(x) && a.as_str() == b.as_str())
            .then_some(0);
    }
}

pub(crate) fn is_mark(letter: char) -> bool {
    matches!(letter, '\u{0591}'..='\u{05bd}' | '\u{05bf}' | '\u{05c1}'..='\u{05c2}' | '\u{05c4}'..='\u{05c5}' | '\u{05c7}')
}

pub(crate) fn is_spelling_decoration(letter: char) -> bool {
    is_mark(letter) || matches!(letter, '׳' | '״' | '\'' | '"')
}

fn spelling_letters(word: &str, decorated: bool) -> Option<Vec<(char, String)>> {
    let mut letters: Vec<(char, String)> = Vec::new();
    for letter in word.chars() {
        if ('א'..='ת').contains(&letter) {
            letters.push((letter, String::new()));
        } else if decorated && is_spelling_decoration(letter) {
            letters.last_mut()?.1.push(letter);
        } else {
            return None;
        }
    }
    Some(letters)
}

fn substitution_cost(a: char, b: char) -> u32 {
    if medial(a) == medial(b) {
        return FINAL_FORM_COST;
    }
    static POSITIONS: OnceLock<[Option<(i32, i32)>; 27]> = OnceLock::new();
    let positions = POSITIONS.get_or_init(|| {
        std::array::from_fn(|index| {
            let letter = char::from_u32('א' as u32 + index as u32).unwrap();
            let key = crate::keymap::convert_selection(&letter.to_string());
            super::qwerty_pos(key.as_bytes()[0])
        })
    });
    if let (Some((row_a, col_a)), Some((row_b, col_b))) = (
        positions[(a as u32 - 'א' as u32) as usize],
        positions[(b as u32 - 'א' as u32) as usize],
    ) {
        if (row_a - row_b).abs() <= 1 && (col_a - col_b).abs() <= 2 {
            return if row_a == row_b {
                super::COST_ADJACENT_ROW
            } else {
                super::COST_ADJACENT_DIAG
            };
        }
    }
    100
}

fn vowel_cost(letter: char) -> u32 {
    if matches!(letter, 'ו' | 'י') {
        55
    } else {
        100
    }
}

fn medial(letter: char) -> char {
    match letter {
        'ך' => 'כ',
        'ם' => 'מ',
        'ן' => 'נ',
        'ף' => 'פ',
        'ץ' => 'צ',
        _ => letter,
    }
}

fn valid_finals(word: &[(char, String)]) -> bool {
    word.iter().enumerate().all(|(index, &(letter, _))| {
        if index + 1 == word.len() {
            !matches!(letter, 'כ' | 'מ' | 'נ' | 'פ' | 'צ')
        } else {
            medial(letter) == letter
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_edit_stems_skip_decorated_dictionary_entries() {
        let words = ["אג'נדה", "אג-נדה", "אגַנדה"];
        let dict = Dict::of(&words);
        let freq = Freq::of(&words.map(|word| (word, 1)));
        for explicit in [true, false] {
            search_two_edits("אגגנדה", dict, freq, 20_000, explicit, |word, _| {
                panic!("plain spelling proposed a decorated form {word}");
            });
        }
    }

    #[test]
    fn explicit_spelling_reaches_long_words_without_relaxing_automatic_limits() {
        let target = "וכשלאלקטרואנצפלוגרפיותיהם";
        let d = Dict::of(&[target]);
        let mut chars: Vec<_> = target.chars().collect();
        chars.swap(10, 11);
        for extra in [false, true] {
            let mut typed: String = chars.iter().collect();
            if extra {
                typed.push('ם');
            }
            assert!(
                correction_suggestions(&typed, d, Freq::EMPTY, None).contains(&target.to_owned()),
                "{typed}"
            );
            assert_eq!(correct(&typed, d, Freq::EMPTY, None), None);
        }
        let target = format!("{}ים", "אב".repeat(31));
        let d = Dict::of(&[&target]);
        let typed = format!("{}מ", target.chars().take(63).collect::<String>());
        assert!(correction_suggestions(&typed, d, Freq::EMPTY, None).contains(&target));
        assert!(correction_suggestions(&format!("{typed}מ"), d, Freq::EMPTY, None).is_empty());
    }

    #[test]
    fn explicit_correction_reaches_unranked_words_and_all_pages() {
        let d = Dict::of(&[
            "שלום", "שלוב", "שלוח", "שלוט", "שלול", "שלון", "שלוף", "שלוש",
        ]);
        let offers = correction_suggestions("שלומ", d, Freq::EMPTY, None);
        for expected in [
            "שלום", "שלוב", "שלוח", "שלוט", "שלול", "שלון", "שלוף", "שלוש",
        ] {
            assert!(
                offers.iter().any(|word| word == expected),
                "{expected}: {offers:?}"
            );
        }
        assert_eq!(correct("שלומ", d, Freq::EMPTY, None), None);
        let d = Dict::of(&["אוניברסיטה"]);
        assert!(correction_suggestions("אוניברסיטטהח", d, Freq::EMPTY, None)
            .contains(&"אוניברסיטה".to_owned()));
    }

    #[test]
    fn conversational_hebrew_never_replaces_with_a_different_word() {
        let mut wanted = 0;
        let mut repaired = 0;
        let mut protected = 0;
        for row in include_str!("../../tests/data/hebrew_conversation.tsv")
            .lines()
            .filter(|row| !row.starts_with('#') && !row.is_empty())
        {
            let fields: Vec<_> = row.split('\t').collect();
            assert_eq!(fields.len(), 3);
            let (typed, expected) = (fields[1], fields[2]);
            let assessment = assess(
                typed,
                crate::dictionary::he_dict(),
                crate::dictionary::he_freq(),
                None,
            );
            let actual = assessment.correction.as_deref().unwrap_or(typed);
            assert!(
                actual == expected || actual == typed,
                "{}: {typed} became {actual}, expected {expected}\n{}",
                fields[0],
                assessment.details
            );
            if typed == expected {
                protected += 1;
            } else {
                wanted += 1;
                repaired += usize::from(actual == expected);
            }
        }
        eprintln!("Conversational Hebrew: {protected} protected, {repaired}/{wanted} repairs, zero wrong replacements");
        assert!(repaired >= 4, "repair coverage regressed");
    }

    #[test]
    fn visible_source_controls_context_for_keeping_the_literal_word() {
        let d = Dict::of(&["מסמך"]);
        let f = Freq::of(&[("מסמך", 100)]);
        let mut context = PhraseContext::default();
        for _ in 0..2 {
            context.retain("זזמקור");
            context.retain("מקור");
        }
        context.retain("זזמקור");
        let mut config = Config::global().as_ref().clone();
        config.spell_enabled = true;
        config.spell_min_len = 4;
        config.spell_max_dist = 1;
        config.spell_max_rank = 20_000;
        let literal = assess_with_visible("מסמךך", "מקור", d, f, Some(&context), &config);
        let unrelated = assess_with_visible("מסמךך", "other", d, f, Some(&context), &config);
        let keep_score = |assessment: &super::super::Assessment| {
            assessment
                .details
                .split("Keep original: score ")
                .nth(1)
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .parse::<f32>()
                .unwrap()
        };
        assert_eq!(
            literal.best.as_ref().unwrap().text,
            unrelated.best.as_ref().unwrap().text
        );
        assert_eq!(
            literal.best.as_ref().unwrap().score,
            unrelated.best.as_ref().unwrap().score
        );
        assert!(
            (keep_score(&unrelated) - keep_score(&literal) - 8.0).abs() < 0.01,
            "{}\n{}",
            literal.details,
            unrelated.details,
        );
    }

    #[test]
    fn cheap_hebrew_repairs_use_the_configured_rank_ceiling() {
        let mut config = Config::global().as_ref().clone();
        config.spell_enabled = true;
        config.spell_min_len = 4;
        config.spell_max_dist = 1;
        config.spell_max_rank = 40_000;
        let d = Dict::of(&["מסמך"]);
        let f = Freq::of(&[("מסמך", 35_000)]);
        let repaired = assess_with("מסמךך", d, f, None, &config);
        assert_eq!(
            repaired.correction.as_deref(),
            Some("מסמך"),
            "{}",
            repaired.details
        );
        assert!(repaired.details.contains("edit cost 55"));
        let rejected = assess_with("מסמז", d, f, None, &config);
        assert_eq!(
            rejected.correction, None,
            "an arbitrary substitution retains the tighter gate"
        );
        assert!(rejected
            .details
            .contains("Rejected by frequency-rank gate: מסמך"));
        assert_eq!(
            assess_with(
                "שלופ",
                Dict::of(&["שלום"]),
                Freq::of(&[("שלום", 30_000)]),
                None,
                &config
            )
            .correction
            .as_deref(),
            Some("שלום")
        );
        config.spell_max_rank = 30_000;
        let rejected = assess_with("מסמךך", d, f, None, &config);
        assert_eq!(rejected.correction, None);
        assert!(rejected.details.contains("frequency rank 35000"));
        config.spell_max_dist = 0;
        assert!(assess_with("מסמךך", d, f, None, &config)
            .details
            .contains("disabled"));
    }

    #[test]
    fn service_possessive_repair_uses_the_plural_frequency() {
        let dict = crate::dictionary::he_dict();
        let freq = crate::dictionary::he_freq();
        let mut config = Config {
            spell_max_dist: 1,
            spell_max_rank: 15_000,
            ..Config::default()
        };
        let rejected = assess_with("שירותיהמ", dict, freq, None, &config);
        assert_eq!(rejected.correction, None, "{}", rejected.details);
        assert!(rejected
            .details
            .contains("Rejected by frequency-rank gate: שירותיהם"));
        config.spell_max_rank = 30_000;
        let accepted = assess_with("שירותיהמ", dict, freq, None, &config);
        assert_eq!(accepted.correction.as_deref(), Some("שירותיהם"));
        assert!(accepted
            .details
            .contains("ranked dictionary stem \"שירותים\""));
    }

    #[test]
    fn a_ranked_deeper_stem_survives_a_shallow_dictionary_collision() {
        for d in [
            Dict::of(&["מקלדת", "כשמקלדת", "שמקלדת"]),
            Dict::of(&["מקלדת", "כשמקלדת", "שמקלדת", "וכשמקלדת"]),
        ] {
            for f in [
                Freq::of(&[("מקלדת", 500)]),
                Freq::of(&[("מקלדת", 500), ("כשמקלדת", 70_000), ("שמקלדת", 60_000)]),
            ] {
                let suggestions = correction_suggestions("וכשמקלדתת", d, f, None);
                assert!(
                    suggestions.iter().any(|word| word == "וכשמקלדת"),
                    "{suggestions:?}"
                );
                assert!(!unranked_repeat_base("וכשמקלדתת", "וכשמקלדת", d, f));
                let mut config = Config::global().as_ref().clone();
                config.spell_enabled = true;
                config.spell_max_dist = 1;
                config.spell_max_rank = 30_000;
                assert_eq!(
                    assess_with("וכשמקלדתת", d, f, None, &config)
                        .correction
                        .as_deref(),
                    Some("וכשמקלדת")
                );
            }
        }
        let d = Dict::of(&["מקלדת", "וכשמקלדת"]);
        let f = Freq::of(&[("מקלדת", 500), ("וכשמקלדת", 70_000)]);
        assert!(
            correction_suggestions("וכשמקלדתת", d, f, None).contains(&"וכשמקלדת".to_owned()),
            "explicit correction must reach a directly attested rare word"
        );
    }

    #[test]
    fn repeated_key_in_a_listed_plural_obeys_the_discounted_singular_rank() {
        let d = Dict::of(&["מקלדות", "מקלדת"]);
        let f = Freq::of(&[("מקלדת", 32_000)]);
        let mut config = Config::global().as_ref().clone();
        config.spell_enabled = true;
        config.spell_max_dist = 1;
        config.spell_max_rank = 64_000;
        let accepted = assess_with("המקלדוות", d, f, None, &config);
        assert_eq!(
            accepted.correction.as_deref(),
            Some("המקלדות"),
            "{}",
            accepted.details
        );
        assert_eq!(accepted.best.unwrap().rank, 64_000);
        for missing in [Dict::of(&["מקלדת"]), Dict::of(&["מקלדות"])] {
            assert_eq!(
                assess_with("המקלדוות", missing, f, None, &config).correction,
                None
            );
        }
        config.spell_max_rank -= 1;
        assert_eq!(
            assess_with("המקלדוות", d, f, None, &config).correction,
            None
        );
    }

    #[test]
    fn protected_or_ambiguous_hebrew_forms_still_offer_explicit_repairs() {
        let d = crate::dictionary::he_dict();
        let f = crate::dictionary::he_freq();
        for (typed, desired) in [
            ("הספררים", "הספרים"),
            ("התכניית", "התכנית"),
            ("מחשבב", "מחשב"),
            ("המקלדוות", "המקלדות"),
            ("הספריימ", "הספרים"),
            ("משיממה", "משימה"),
            ("בקקשה", "בקשה"),
            ("מקששים", "מקשים"),
            ("סיכומ", "סיכום"),
            ("חבריים", "חברים"),
            ("מקוום", "מקום"),
            ("איחורם", "איחורים"),
        ] {
            let offers = correction_suggestions(typed, d, f, None);
            assert!(
                offers
                    .iter()
                    .take(MAX_CANDIDATES)
                    .any(|offer| offer == desired),
                "{typed}: {offers:?}"
            );
        }
    }

    #[test]
    fn triple_repeat_requires_a_unique_direct_long_internal_collapse() {
        let d = Dict::of(&["המחשבים", "המחשביים"]);
        let f = Freq::of(&[("המחשבים", 8_697)]);
        let mut config = Config::global().as_ref().clone();
        config.spell_enabled = true;
        config.spell_max_dist = 2;
        config.spell_max_rank = 75_000;
        let assessment = assess_with("המחשבייים", d, f, None, &config);
        assert_eq!(
            assessment.correction.as_deref(),
            Some("המחשבים"),
            "{}",
            assessment.details
        );
        assert!(assessment.details.contains("triple repeat"));
        config.spell_max_dist = 1;
        assert_eq!(
            assess_with("המחשבייים", d, f, None, &config).correction,
            None
        );
        for (word, proposed) in [
            ("המחשבייים", "המחקרים"),
            ("המחשביייים", "המחשביים"),
            ("המחשביייבב", "המחשביבב"),
            ("המחשבייי", "המחשבי"),
            ("היייים", "היים"),
            ("המחשבבבים", "המחשבים"),
        ] {
            assert!(!internal_triple_collapse(word, proposed));
        }
    }

    #[test]
    fn a_repeated_key_does_not_justify_an_unrelated_frequent_neighbor() {
        let assessment = assess(
            "מחחב",
            Dict::of(&["מחב", "מיחב"]),
            Freq::of(&[("מיחב", 3_000)]),
            None,
        );
        assert_eq!(assessment.correction, None, "{}", assessment.details);
        assert_eq!(assessment.best.unwrap().text, "מיחב");
        assert!(assessment.details.contains("keeping the original token"));
    }

    #[test]
    fn hebrew_assessments_explain_ambiguity_prefixes_and_protection() {
        let ambiguous = assess(
            "שלוב",
            Dict::of(&["שלום", "שלוש"]),
            Freq::of(&[("שלום", 100), ("שלוש", 100)]),
            None,
        );
        assert_eq!(ambiguous.correction, None);
        for evidence in [
            "שלום: score",
            "שלוש: score",
            "Score gap:",
            "required minimum: 20.00",
            "Keep original:",
        ] {
            assert!(
                ambiguous.details.contains(evidence),
                "{}",
                ambiguous.details
            );
        }
        let prefixed = assess(
            "במחבש",
            Dict::of(&["מחשב"]),
            Freq::of(&[("מחשב", 100)]),
            None,
        );
        assert_eq!(prefixed.correction.as_deref(), Some("במחשב"));
        assert!(prefixed.details.contains("ranked dictionary stem \"מחשב\""));
        assert!(prefixed.details.contains("cost surcharge 12"));
        assert!(assess("שלום", Dict::of(&["שלום"]), Freq::EMPTY, None)
            .details
            .contains("Protected Hebrew dictionary word"));
        assert!(assess("שָלום", Dict::of(&["שלום"]), Freq::EMPTY, None)
            .details
            .contains("attached marks"));
    }

    #[test]
    fn hebrew_learning_classifies_only_single_script_single_edit_pairs() {
        for (typed, corrected, class) in [
            ("מחבש", "מחשב", 0),
            ("שלופ", "שלום", 1),
            ("מסמךך", "מסמך", 2),
            ("אב", "א", 2),
            ("א", "אב", 2),
            ("בא", "אב", 0),
            ("ספור", "סיפור", 2),
        ] {
            assert_eq!(typo_class(typed, corrected), Some(class), "{typed}");
            assert_eq!(
                super::super::class_discount(typo_class(typed, corrected), [1; 3]),
                0.0
            );
            assert_eq!(
                super::super::class_discount(typo_class(typed, corrected), [2; 3]),
                4.0
            );
            assert_eq!(
                super::super::class_discount(typo_class(typed, corrected), [u64::MAX; 3]),
                super::super::MAX_TYPO_DISCOUNT
            );
        }
        for (typed, corrected) in [
            ("שלום", "שלום"),
            ("שלומ", "שלום"),
            ("מכחב", "מחשב"),
            ("שָלום", "שלום"),
            ("hello", "שלום"),
            ("", "שלום"),
        ] {
            assert_eq!(typo_class(typed, corrected), None, "{typed}");
        }
    }

    #[test]
    fn keyboard_neighbors_rank_ahead_of_distant_substitutions() {
        assert_eq!(substitution_cost('מ', 'ם'), 30);
        assert_eq!(substitution_cost('פ', 'ם'), super::super::COST_ADJACENT_ROW);
        assert_eq!(substitution_cost('ת', 'ץ'), super::super::COST_ADJACENT_ROW);
        assert_eq!(
            substitution_cost('ש', 'ז'),
            super::super::COST_ADJACENT_DIAG
        );
        assert_eq!(substitution_cost('פ', 'ש'), 100);
        let dict = Dict::of(&["שלום", "שלוש"]);
        let freq = Freq::of(&[("שלום", 100), ("שלוש", 100)]);
        assert_eq!(correction_suggestions("שלופ", dict, freq, None)[0], "שלום");
    }

    #[test]
    fn manual_repairs_keep_attached_marks_and_quotes() {
        let dict = Dict::of(&["שלום", "מחשב"]);
        let freq = Freq::of(&[("שלום", 10), ("מחשב", 20)]);
        for (typed, expected) in [
            ("שָׁלוֹמ", "שָׁלוֹם"),
            ("לָוֹם", "שלָוֹם"),
            ("שָׁוֹם", "שָׁלוֹם"),
            ("שָׁלֹם", "שָׁלֹום"),
            ("שָׁלוֹ", "שָׁלוֹם"),
            ("שלו״מ", "שלו״ם"),
            ("שלו׳מ", "שלו׳ם"),
            ("שלו'מ", "שלו'ם"),
            ("שלו\"מ", "שלו\"ם"),
            ("שָׁלוֹום", "שָׁלוֹם"),
            ("מחַבש", "מחַשב"),
        ] {
            assert_eq!(
                correction_suggestions(typed, dict, freq, None)[0],
                expected,
                "{typed}"
            );
            assert_eq!(correct(typed, dict, freq, None), None, "{typed}");
        }
        assert!(suggestions("שָׁלוֹם", dict, freq, None).is_empty());
        assert!(correction_suggestions("שָׁלוֹםזַ", dict, freq, None).is_empty());
        for malformed in ["ָשלום", "׳שלום", "שלום-ם", "שלום1", "שלוםx"] {
            assert!(correction_suggestions(malformed, dict, freq, None).is_empty());
        }
        let keys: Vec<_> = "שָׁלוֹמַ!".chars().collect();
        let offers = crate::dictionary::correction_candidates(
            &keys,
            Some,
            |_| false,
            dict,
            Some(crate::types::Language::Hebrew),
            None,
        );
        assert_eq!(offers[0], "שָׁלוֹםַ!");
        let public_offers = |text: &str| {
            let keys: Vec<_> = text.chars().collect();
            crate::dictionary::correction_candidates(
                &keys,
                Some,
                |_| false,
                dict,
                Some(crate::types::Language::Hebrew),
                None,
            )
        };
        for quote in ['׳', '״', '\'', '"'] {
            let typed = format!("שלוםז{quote}!");
            assert!(public_offers(&typed).is_empty(), "{typed}");
            let typed = format!("שלומ{quote}!");
            assert_eq!(public_offers(&typed)[0], format!("שלום{quote}!"));
        }
        assert_eq!(public_offers("'שלוםז'!")[0], "'שלום'!");
    }

    #[test]
    fn explicit_correction_ignores_automatic_spelling_settings() {
        let dict = Dict::of(&["שלום", "שלוש", "שלם"]);
        let freq = Freq::of(&[("שלום", 100), ("שלוש", 100), ("שלם", 30_000)]);
        let mut config = Config::global().as_ref().clone();
        config.spell_enabled = false;
        config.spell_min_len = 10;
        config.spell_max_dist = 0;
        config.spell_max_rank = 0;
        for (typed, expected) in [("שלומ", "שלום"), ("שלום", "שלוש"), ("של", "שלם")]
        {
            let offers = ranked_candidates(typed, dict, freq, None, Request::Correction, &config);
            assert!(
                offers.iter().any(|(word, _)| word == expected),
                "{typed}: {offers:?}"
            );
            assert!(!offers.iter().any(|(word, _)| word == typed));
            for request in [Request::Automatic, Request::Completion] {
                assert!(ranked_candidates(typed, dict, freq, None, request, &config).is_empty());
            }
        }
        for typed in ["ש", "שלומ!", "של1מ", "http://שלומ", "שלוםx"] {
            assert!(
                ranked_candidates(typed, dict, freq, None, Request::Correction, &config).is_empty()
            );
        }
        let offers = correction_suggestions("שלום", dict, freq, None);
        assert!(!offers.is_empty());
        assert!(!offers.iter().any(|word| word == "שלום"));
        assert!(!offers.is_empty());
        assert_eq!(offers, correction_suggestions("שלום", dict, freq, None));
    }

    #[test]
    fn automatic_repairs_require_a_clear_winner() {
        let dict = Dict::of(&["שלום", "מחשב", "סיפור"]);
        let freq = Freq::of(&[("שלום", 10), ("מחשב", 20), ("סיפור", 30)]);
        for (typed, expected) in [("שלומ", "שלום"), ("מחבש", "מחשב"), ("ספור", "סיפור")]
        {
            assert_eq!(correct(typed, dict, freq, None).as_deref(), Some(expected));
        }
        for typed in ["שלום", "בשלום", "של", "שלומ!", "של1מ"] {
            assert_eq!(correct(typed, dict, freq, None), None, "{typed}");
        }
        let tied = Dict::of(&["שלום", "שלוש"]);
        let ranks = Freq::of(&[("שלום", 100), ("שלוש", 100)]);
        assert_eq!(suggestions("שלוב", tied, ranks, None).len(), 2);
        assert_eq!(correct("שלוב", tied, ranks, None), None);
        assert_eq!(correct("שלומ", dict, Freq::EMPTY, None), None);
    }

    #[test]
    fn long_hebrew_stems_recover_two_cheap_slips_without_widening_short_words() {
        let dict = Dict::of(&["אינטרנט", "מחשבים", "מערכות", "מחשב"]);
        let freq = Freq::of(&[
            ("אינטרנט", 500),
            ("מחשבים", 600),
            ("מערכות", 700),
            ("מחשב", 20),
        ]);
        let mut config = Config::global().as_ref().clone();
        for (typed, expected) in [
            ("אינטררנטט", "אינטרנט"),
            ("מחששבבים", "מחשבים"),
            ("מעכרותת", "מערכות"),
            ("וכשמחששבבים", "וכשמחשבים"),
        ] {
            let result = assess_with(typed, dict, freq, None, &config);
            assert_eq!(
                result.correction.as_deref(),
                Some(expected),
                "{typed}: {}",
                result.details
            );
            config.spell_max_dist = 1;
            assert_eq!(
                assess_with(typed, dict, freq, None, &config).correction,
                None,
                "{typed}"
            );
            config.spell_max_dist = 3;
            config.spell_max_rank = 100;
            assert_eq!(
                assess_with(typed, dict, freq, None, &config).correction,
                None,
                "{typed}"
            );
            config.spell_max_rank = 50_000;
        }
        for typed in [
            "מחששבב",
            "אינטררננטט",
            "מחשבים",
            "במחשבים",
            "מחששבבים1",
            "מַחששבבים",
        ] {
            assert_eq!(
                assess_with(typed, dict, freq, None, &config).correction,
                None,
                "{typed}"
            );
        }
    }

    #[test]
    fn two_edit_hebrew_repairs_allow_costlier_slips_within_configured_limits() {
        let dict = Dict::of(&["אינטרנט"]);
        let freq = Freq::of(&[("אינטרנט", 5_000)]);
        let mut config = Config::global().as_ref().clone();
        for (typed, expected) in [("אינרטנ", "אינטרנט"), ("וכשאינרטנ", "וכשאינטרנט")]
        {
            let result = assess_with(typed, dict, freq, None, &config);
            assert_eq!(
                result.correction.as_deref(),
                Some(expected),
                "{}",
                result.details
            );
            assert!(result.details.contains("stem rank at most 10000"));
            config.spell_max_dist = 1;
            let conservative = assess_with(typed, dict, freq, None, &config);
            assert_eq!(conservative.correction, None);
            assert!(conservative
                .details
                .contains("Two-edit repairs are disabled"));
            config.spell_max_dist = 3;
            config.spell_max_rank = 1_000;
            assert_eq!(
                assess_with(typed, dict, freq, None, &config).correction,
                None
            );
            config.spell_max_rank = crate::config::DEFAULT_SPELL_MAX_RANK;
        }
    }

    #[test]
    fn two_edit_hebrew_repairs_keep_ambiguity_and_explicit_request_independence() {
        let dict = Dict::of(&["מערכות", "מערכים"]);
        let freq = Freq::of(&[("מערכות", 100), ("מערכים", 100)]);
        let mut config = Config::global().as_ref().clone();
        assert_eq!(
            assess_with("מעכרותת", dict, freq, None, &config)
                .correction
                .as_deref(),
            Some("מערכות")
        );
        config.spell_enabled = false;
        config.spell_max_dist = 0;
        config.spell_max_rank = 0;
        assert!(
            ranked_candidates("מעכרותת", dict, freq, None, Request::Correction, &config)
                .iter()
                .any(|(word, _)| word == "מערכות")
        );

        let dict = Dict::of(&["מחשבים", "מחשבום"]);
        let freq = Freq::of(&[("מחשבים", 100), ("מחשבום", 100)]);
        config.spell_enabled = true;
        config.spell_max_dist = 3;
        config.spell_max_rank = 50_000;
        assert_eq!(
            assess_with("מחששבם", dict, freq, None, &config).correction,
            None
        );
    }

    #[test]
    fn repairs_hebrew_letters_and_supported_prefixes() {
        let dict = Dict::of(&["שלום", "מחשב", "סיפור"]);
        let freq = Freq::of(&[("שלום", 10), ("מחשב", 20), ("סיפור", 30)]);
        for (typed, expected) in [
            ("שלומ", "שלום"),
            ("סיפר", "סיפור"),
            ("שלוום", "שלום"),
            ("ספור", "סיפור"),
            ("מחבש", "מחשב"),
            ("במחבש", "במחשב"),
            ("וכשבמחבש", "וכשבמחשב"),
        ] {
            assert_eq!(
                suggestions(typed, dict, freq, None)
                    .first()
                    .map(String::as_str),
                Some(expected),
                "{typed}"
            );
        }
        for typed in ["שלום", "בשלום", "שלוםx", "של", "שלומ!", "של1מ"] {
            assert!(suggestions(typed, dict, freq, None).is_empty(), "{typed}");
        }
        assert!(suggestions("שלומ", dict, Freq::EMPTY, None).is_empty());
    }

    #[test]
    fn transposition_with_final_form_keeps_rank_and_distance_gates() {
        let dict = Dict::of(&["טלפון"]);
        let freq = Freq::of(&[("טלפון", 951)]);
        let mut config = Config::global().as_ref().clone();
        assert_eq!(
            assess_with("טלופנ", dict, freq, None, &config)
                .correction
                .as_deref(),
            Some("טלפון")
        );
        config.spell_max_dist = 1;
        assert_eq!(
            assess_with("טלופנ", dict, freq, None, &config).correction,
            None
        );
        config.spell_max_dist = 2;
        config.spell_max_rank = 100;
        assert_eq!(
            assess_with("טלופנ", dict, freq, None, &config).correction,
            None
        );
        assert_eq!(
            assess_with("טלופנ", dict, Freq::EMPTY, None, &config).correction,
            None
        );
    }

    #[test]
    fn transposition_can_move_a_final_letter_inside_the_word() {
        let dict = Dict::of(&["אנחנו"]);
        let freq = Freq::of(&[("אנחנו", 24)]);
        let mut config = Config::global().as_ref().clone();
        config.spell_max_dist = 2;
        config.spell_max_rank = 1_000;
        let typed = "אנחון";
        assert_eq!(
            assess_with(typed, dict, freq, None, &config)
                .correction
                .as_deref(),
            Some("אנחנו")
        );
        assert_eq!(correction_suggestions(typed, dict, freq, None), ["אנחנו"]);
        let real_words = Dict::of(&["אנחון", "אנחנו"]);
        assert_eq!(
            assess_with(typed, real_words, freq, None, &config).correction,
            None
        );
        config.spell_max_rank = 23;
        assert_eq!(
            assess_with(typed, dict, freq, None, &config).correction,
            None
        );
        config.spell_max_rank = 1_000;
        config.spell_max_dist = 1;
        assert_eq!(
            assess_with(typed, dict, freq, None, &config).correction,
            None
        );
    }

    #[test]
    fn final_letters_are_only_offered_at_word_end() {
        assert!(valid_finals(&spelling_letters("שלום", false).unwrap()));
        assert!(!valid_finals(&spelling_letters("שםום", false).unwrap()));
        assert!(!valid_finals(&spelling_letters("שלומ", false).unwrap()));
    }

    #[test]
    fn completion_request_exposes_hebrew_spelling_offers() {
        let keys: Vec<char> = "שלומ".chars().collect();
        let offers = crate::dictionary::complete_candidates(
            &keys,
            Some,
            |_| false,
            Dict::of(&["שלום"]),
            Some(crate::types::Language::Hebrew),
            None,
        );
        assert_eq!(offers.first().map(String::as_str), Some("שלום"));
    }
}
