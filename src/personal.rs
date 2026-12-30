//! Passive intelligence: personal frequency, confusion pairs, typing patterns.
//!
//! All three are built by watching what the user actually does — accepted fixes,
//! undo gestures, completions taken, and raw timing — and written to files in
//! the config directory so they survive restarts. This is deliberately opt-in:
//! word-frequency and confusion files can contain sensitive text even though
//! they never leave the machine.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use crate::complete::config_dir;
use crate::config::Config;
use crate::platform::engine::TimingKey;

/// Where personal data lives.
const PERSONAL_DIR: &str = "personal";

/// Personal frequency file: `word<TAB>count` per line, most frequent first.
const PERSONAL_FREQ_FILE: &str = "freq.txt";

/// Confusion pairs file: `typed<TAB>corrected<TAB>count<TAB>decayed_at` per line.
const CONFUSIONS_FILE: &str = "confusions.txt";

/// Typing pattern profile: aggregated statistics, JSON-ish text for readability.
const PROFILE_FILE: &str = "profile.txt";
const RULE_STATS_FILE: &str = "rules.txt";
const RULES: [&str; 5] = [
    "layout",
    "split",
    "spelling",
    "abbreviation",
    "layout+spelling",
];

const USEFULNESS_FILE: &str = "usefulness.txt";
const ABSTAIN_FILE: &str = "abstains.txt";
const ABSTAIN_TAGS: [&str; 11] = [
    "english_no_candidate",
    "english_candidate_gap",
    "english_keep_original",
    "hebrew_no_candidate",
    "hebrew_candidate_gap",
    "hebrew_keep_original",
    "bilingual_ambiguous",
    "joint_intent_ambiguous",
    "preference_rejected",
    "possible_hebrew_name",
    "possible_name",
];
const USE_NAMES: [&str; 7] = [
    "completion_sessions",
    "completion_cycle_taps",
    "completion_accepted",
    "completion_first_choice",
    "completion_abandoned",
    "automatic_corrections",
    "correction_undos",
];
static USE_DIRTY: AtomicBool = AtomicBool::new(false);
static ABSTAIN_DIRTY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
pub(crate) enum UseEvent {
    Session,
    CycleTap,
    Accepted,
    FirstChoice,
    Abandoned,
    Correction,
    Undo,
}

fn usefulness() -> &'static Mutex<[u64; 7]> {
    static COUNTS: OnceLock<Mutex<[u64; 7]>> = OnceLock::new();
    COUNTS.get_or_init(|| {
        let text = read_personal(USEFULNESS_FILE);
        Mutex::new(parse_usefulness(&text))
    })
}

fn parse_usefulness(text: &str) -> [u64; 7] {
    let mut counts = [0; 7];
    for line in text.lines() {
        if let Some((name, count)) = line.split_once('\t') {
            if let (Some(index), Ok(count)) = (
                USE_NAMES.iter().position(|known| *known == name),
                count.parse(),
            ) {
                counts[index] = count;
            }
        }
    }
    counts
}

pub(crate) fn record_use(event: UseEvent) {
    if !Config::global().rule_stats_enabled {
        return;
    }
    if let Ok(mut counts) = usefulness().lock() {
        increment(&mut counts[event as usize]);
        mark_dirty(&USE_DIRTY);
    }
}

#[cfg(test)]
pub(crate) fn usefulness_counts() -> [u64; 7] {
    *usefulness().lock().unwrap()
}

pub(crate) fn usefulness_summary() -> String {
    let counts = usefulness()
        .lock()
        .map(|counts| *counts)
        .unwrap_or_default();
    format!("{} accepted / {} offers, {} first choice, {} cycle taps, {} abandoned; {} correction undos / {} corrections",
        counts[2], counts[0], counts[3], counts[1], counts[4], counts[6], counts[5])
}

fn flush_usefulness() -> std::io::Result<()> {
    let Some(path) = personal_path(USEFULNESS_FILE) else {
        return Ok(());
    };
    let counts = *usefulness()
        .lock()
        .map_err(|_| std::io::Error::other("usefulness statistics lock poisoned"))?;
    let mut text =
        String::from("# Aggregate usefulness counts; no typed text or application identities.\n");
    for (name, count) in USE_NAMES.iter().zip(counts) {
        text.push_str(&format!("{name}\t{count}\n"));
    }
    write_private(&path, &text)
}

/// Max entries kept in each file. Kept bounded so a long-running daemon
/// doesn't accumulate unbounded memory/disk.
const MAX_PERSONAL_ENTRIES: usize = 5000;

/// How often to flush dirty state to disk (seconds).
const FLUSH_INTERVAL: Duration = Duration::from_secs(30);

/// Minimum word length to enter personal frequency (filters single letters, etc.).
const MIN_WORD_LEN: usize = 3;

static FREQ_DIRTY: AtomicBool = AtomicBool::new(false);
static CONFUSIONS_DIRTY: AtomicBool = AtomicBool::new(false);
static PROFILE_DIRTY: AtomicBool = AtomicBool::new(false);
static RULE_STATS_DIRTY: AtomicBool = AtomicBool::new(false);

fn increment(count: &mut u64) {
    *count = count.saturating_add(1);
}

fn rule_stats() -> &'static Mutex<[[u64; 2]; RULES.len()]> {
    static STATS: OnceLock<Mutex<[[u64; 2]; RULES.len()]>> = OnceLock::new();
    STATS.get_or_init(|| {
        let saved = read_personal(RULE_STATS_FILE);
        Mutex::new(parse_rule_stats(&saved))
    })
}

fn parse_rule_stats(text: &str) -> [[u64; 2]; RULES.len()] {
    let mut counts = [[0; 2]; RULES.len()];
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let mut fields = line.split('\t');
        let (Some(tag), Some(applied), Some(undone), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let (Some(index), Ok(applied), Ok(undone)) = (
            RULES.iter().position(|known| *known == tag),
            applied.parse(),
            undone.parse(),
        ) {
            counts[index] = [applied, undone];
        }
    }
    counts
}

fn rule_stats_text(counts: [[u64; 2]; RULES.len()]) -> String {
    let mut out = String::from("# rule\tautomatic corrections\tundos\n");
    for (tag, [applied, undone]) in RULES.iter().zip(counts) {
        out.push_str(&format!("{tag}\t{applied}\t{undone}\n"));
    }
    out
}

/// Count a completed automatic correction or its undo, without its text.
pub fn record_rule(tag: &str, undone: bool) {
    if !Config::global().rule_stats_enabled {
        return;
    }
    let Some(index) = RULES.iter().position(|known| *known == tag) else {
        return;
    };
    record_use(if undone {
        UseEvent::Undo
    } else {
        UseEvent::Correction
    });
    if let Ok(mut counts) = rule_stats().lock() {
        increment(&mut counts[index][usize::from(undone)]);
        mark_dirty(&RULE_STATS_DIRTY);
    }
}

fn flush_rule_stats() -> std::io::Result<()> {
    let Some(path) = personal_path(RULE_STATS_FILE) else {
        return Ok(());
    };
    let counts = *rule_stats()
        .lock()
        .map_err(|_| std::io::Error::other("rule statistics lock poisoned"))?;
    let out = rule_stats_text(counts);
    write_private(&path, &out)
}

fn abstain_stats() -> &'static Mutex<[[u64; 2]; ABSTAIN_TAGS.len()]> {
    static STATS: OnceLock<Mutex<[[u64; 2]; ABSTAIN_TAGS.len()]>> = OnceLock::new();
    STATS.get_or_init(|| {
        let saved = read_personal(ABSTAIN_FILE);
        Mutex::new(parse_abstain_stats(&saved))
    })
}

/// Aggregate abstentions by deciding gate. `near` counts slots with lead at
/// least 3.0 against the shared threshold; it is a recall hint, not a score.
fn parse_abstain_stats(text: &str) -> [[u64; 2]; ABSTAIN_TAGS.len()] {
    let mut counts = [[0; 2]; ABSTAIN_TAGS.len()];
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let mut fields = line.split('\t');
        let (Some(tag), Some(total), Some(near), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let (Some(index), Ok(total), Ok(near)) = (
            ABSTAIN_TAGS.iter().position(|known| *known == tag),
            total.parse(),
            near.parse(),
        ) {
            counts[index] = [total, near];
        }
    }
    counts
}

fn abstain_stats_text(counts: [[u64; 2]; ABSTAIN_TAGS.len()]) -> String {
    let mut out = String::from("# gate\tabstentions\tnear-threshold\n");
    for (tag, [total, near]) in ABSTAIN_TAGS.iter().zip(counts) {
        out.push_str(&format!("{tag}\t{total}\t{near}\n"));
    }
    out
}

pub(crate) fn record_abstain(abstain: crate::types::Abstain) {
    if !Config::global().rule_stats_enabled {
        return;
    }
    let Some(index) = ABSTAIN_TAGS.iter().position(|known| *known == abstain.tag) else {
        return;
    };
    if let Ok(mut counts) = abstain_stats().lock() {
        increment(&mut counts[index][0]);
        if abstain.lead.is_some_and(|lead| lead >= 3.0) {
            increment(&mut counts[index][1]);
        }
        mark_dirty(&ABSTAIN_DIRTY);
    }
}

fn flush_abstain_stats() -> std::io::Result<()> {
    let Some(path) = personal_path(ABSTAIN_FILE) else {
        return Ok(());
    };
    let counts = *abstain_stats()
        .lock()
        .map_err(|_| std::io::Error::other("abstention statistics lock poisoned"))?;
    write_private(&path, &abstain_stats_text(counts))
}

pub(crate) fn abstention_summary() -> String {
    let counts = abstain_stats()
        .lock()
        .map(|counts| *counts)
        .unwrap_or_default();
    let parts: Vec<String> = ABSTAIN_TAGS
        .iter()
        .zip(counts)
        .filter(|(_, [total, _])| *total != 0)
        .map(|(tag, [total, near])| format!("{tag}={total} ({near} near)"))
        .collect();
    if parts.is_empty() {
        "none recorded".into()
    } else {
        parts.join(", ")
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Personal frequency
// ─────────────────────────────────────────────────────────────────────────────

/// In-memory personal frequency map.
fn personal_freq_map() -> &'static Mutex<HashMap<String, u64>> {
    static MAP: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(load_personal_freq()))
}

/// Load the personal frequency file, or return empty map.
fn load_personal_freq() -> HashMap<String, u64> {
    parse_freq_file(&read_personal(PERSONAL_FREQ_FILE))
}

/// Parse `word<TAB>count` lines.
fn parse_freq_file(text: &str) -> HashMap<String, u64> {
    let mut map = HashMap::<String, u64>::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((word, count)) = line.split_once('\t') {
            if let Ok(count) = count.trim().parse::<u64>() {
                if let Some(word) = frequency_word(word) {
                    if map.len() < MAX_PERSONAL_ENTRIES || map.contains_key(word.as_ref()) {
                        let visits = map.entry(word.into_owned()).or_default();
                        *visits = visits.saturating_add(count);
                    }
                }
            }
        }
    }
    map
}

/// Reject common structured tokens in both saved stores. These checks
/// reduce exposure, but ordinary-looking words can still be sensitive.
fn learnable_token(word: &str) -> bool {
    let body = word.trim_start_matches(['(', '[', '{', '\'', '"']);
    !word.is_empty()
        && word.len() <= crate::types::MAX_WORD_KEYS * 4
        && !body.starts_with('#')
        && !word.contains(['@', '=', '\\', '/'])
        && !body
            .get(..4)
            .is_some_and(|start| start.eq_ignore_ascii_case("www."))
        && !word
            .chars()
            .any(|c| c.is_whitespace() || crate::types::hidden_control(c))
        && word.chars().count() <= crate::types::MAX_WORD_KEYS
        && word.chars().any(char::is_alphabetic)
}

/// Count a word once across different surrounding sentence punctuation.
fn frequency_word(text: &str) -> Option<Cow<'_, str>> {
    let text = text.trim();
    let word = if text.starts_with(['(', '[', '{', '\'', '"']) {
        correction_body(text)
    } else {
        text
    };
    let word = word.trim_end_matches(['.', ',', '!', '?', ':', ';']);
    if !learnable_token(word) {
        return None;
    }
    let folded = crate::complete::fold_for_lookup(word);
    // Lowercasing can expand a single Unicode scalar into several.
    (matches!(folded, Cow::Borrowed(_)) || folded.chars().count() <= crate::types::MAX_WORD_KEYS)
        .then_some(folded)
}

/// Record that `word` was typed/accepted. Call for every finished word that
/// passes basic sanity (length, ascii/hebrew). The map is flushed periodically.
pub fn record_word(word: &str) {
    if !enabled() {
        return;
    }
    let Some(word) = frequency_word(word).filter(|word| word.chars().count() >= MIN_WORD_LEN)
    else {
        return;
    };
    if let Ok(mut map) = personal_freq_map().lock() {
        // Keep the first 5,000 unique words; evict the least common
        // only if tail learning proves more useful than a hard memory bound.
        if map.len() >= MAX_PERSONAL_ENTRIES && !map.contains_key(word.as_ref()) {
            return;
        }
        increment(map.entry(word.into_owned()).or_insert(0));
        mark_dirty(&FREQ_DIRTY);
    }
}

/// Get how many times `word` has been observed locally.
pub fn personal_count(word: &str) -> Option<u64> {
    if !enabled() {
        return None;
    }
    let word = frequency_word(word)?;
    personal_freq_map().lock().ok()?.get(word.as_ref()).copied()
}

/// Repeatedly retained words can be completed even when absent from the dictionary.
pub fn completion_words(relevant: impl Fn(&str) -> bool) -> Vec<String> {
    if !enabled() {
        return Vec::new();
    }
    personal_freq_map()
        .lock()
        .map(|map| {
            map.iter()
                .filter(|(word, count)| **count >= 2 && relevant(word))
                .map(|(word, _)| word.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Boost a candidate's score in completions/spelling based on personal frequency.
/// Returns a multiplier (>= 1.0) applied to the candidate's value.
pub fn personal_boost(word: &str) -> f32 {
    let count = match personal_count(word) {
        Some(count) => count,
        None => return 1.0,
    };
    boost_for_count(count)
}

/// A bounded, monotonic boost: one observation is a hint; ten are the cap.
fn boost_for_count(count: u64) -> f32 {
    1.0 + (count as f32 / 10.0).min(1.0)
}

/// Write personal frequency to disk atomically.
fn flush_personal_freq() -> std::io::Result<()> {
    let Some(path) = personal_path(PERSONAL_FREQ_FILE) else {
        return Ok(());
    };
    let map = match personal_freq_map().lock() {
        Ok(m) => m.clone(),
        Err(_) => return Err(std::io::Error::other("personal frequency lock poisoned")),
    };
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    entries.truncate(MAX_PERSONAL_ENTRIES);
    let mut out = String::from("# Personal word frequency — written by ReCast, safe to edit\n");
    for (word, count) in entries {
        out.push_str(word);
        out.push('\t');
        out.push_str(&count.to_string());
        out.push('\n');
    }
    write_private(&path, &out)
}

// ─────────────────────────────────────────────────────────────────────────────
// Confusion pairs (typed -> corrected)
// ─────────────────────────────────────────────────────────────────────────────

/// Retained votes halve every 30 days, independently of new observations.
const CONFUSION_HALF_LIFE: u64 = 30 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Confusion {
    count: u64,
    decayed_at: u64,
}

impl Confusion {
    fn count_at(self, now: u64) -> u64 {
        let periods = now.saturating_sub(self.decayed_at) / CONFUSION_HALF_LIFE;
        self.count.checked_shr(periods.min(64) as u32).unwrap_or(0)
    }

    fn decay(&mut self, now: u64) {
        self.count = self.count_at(now);
        let periods = now.saturating_sub(self.decayed_at) / CONFUSION_HALF_LIFE;
        self.decayed_at += periods * CONFUSION_HALF_LIFE;
    }
}

type Confusions = HashMap<String, HashMap<String, Confusion>>;

fn confusion_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// Keep the derived counts under the same lock as votes. Updates and undo
// invalidate both languages before publishing a changed map.
#[derive(Default)]
struct ConfusionStore {
    pairs: Confusions,
    stats: Option<TypoStats>,
}

struct TypoStats {
    sampled: u64,
    expires: u64,
    counts: [[u64; 3]; 2],
}

impl ConfusionStore {
    fn edit(&mut self) -> &mut Confusions {
        self.stats = None;
        &mut self.pairs
    }

    fn counts(&mut self, now: u64) -> [[u64; 3]; 2] {
        if let Some(stats) = &self.stats {
            if (stats.sampled..stats.expires).contains(&now) {
                return stats.counts;
            }
        }
        let mut counts = [[0u64; 3]; 2];
        let mut expires = u64::MAX;
        for (typed, corrections) in &self.pairs {
            let language = usize::from(!typed.is_ascii());
            for (corrected, evidence) in corrections {
                let votes = evidence.count_at(now);
                if votes < 2 {
                    continue;
                }
                let class = if language == 0 {
                    crate::spell::typo_class(typed, corrected)
                } else {
                    crate::spell::hebrew::typo_class(typed, corrected)
                };
                if let Some(class) = class {
                    let count = &mut counts[language][class];
                    *count = count.saturating_add(votes);
                    // Decay is per pair. New votes do not restart its clock.
                    let age = now.saturating_sub(evidence.decayed_at) % CONFUSION_HALF_LIFE;
                    let next = now
                        .max(evidence.decayed_at)
                        .saturating_add(CONFUSION_HALF_LIFE - age);
                    expires = expires.min(next);
                }
            }
        }
        self.stats = Some(TypoStats {
            sampled: now,
            expires,
            counts,
        });
        counts
    }
}

fn confusion_store() -> &'static Mutex<ConfusionStore> {
    static STORE: OnceLock<Mutex<ConfusionStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(ConfusionStore {
            pairs: load_confusions(),
            stats: None,
        })
    })
}

/// Load confusions file.
fn load_confusions() -> Confusions {
    let text = read_personal(CONFUSIONS_FILE);
    let map = parse_confusions_file(&text);
    // Save timestamps for legacy entries so their age survives the next restart.
    if !map.is_empty()
        && text.lines().any(|line| {
            let line = line.trim();
            !line.starts_with('#') && line.split('\t').count() == 3
        })
    {
        mark_dirty(&CONFUSIONS_DIRTY);
    }
    map
}

/// Legacy three-column entries start aging when first loaded by this version.
fn parse_confusions_file(text: &str) -> Confusions {
    parse_confusions_at(text, confusion_time())
}

fn parse_confusions_at(text: &str, now: u64) -> Confusions {
    let mut outer: Confusions = HashMap::new();
    let mut entries = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t').map(str::trim);
        if let (Some(typed), Some(corrected), Some(count)) =
            (fields.next(), fields.next(), fields.next())
        {
            if !learnable_token(typed) || !learnable_token(corrected) {
                continue;
            }
            if let Ok(count) = count.parse::<u64>() {
                let decayed_at = match fields.next() {
                    Some(timestamp) => match timestamp.trim().parse::<u64>() {
                        Ok(timestamp) => timestamp.min(now),
                        Err(_) => continue,
                    },
                    None => now,
                };
                let typed = typed.to_lowercase();
                let corrected = corrected.to_lowercase();
                if fields.next().is_none()
                    && typed != corrected
                    && typed.chars().count() <= crate::types::MAX_WORD_KEYS
                    && corrected.chars().count() <= crate::types::MAX_WORD_KEYS
                {
                    let known = outer
                        .get(&typed)
                        .is_some_and(|corrections| corrections.contains_key(&corrected));
                    if known || entries < MAX_PERSONAL_ENTRIES {
                        let corrections = outer.entry(typed).or_default();
                        if corrections
                            .insert(corrected, Confusion { count, decayed_at })
                            .is_none()
                        {
                            entries += 1;
                        }
                    }
                }
            }
        }
    }
    outer
}

/// Record one vote for an automatic correction retained during later typing.
pub fn record_confusion(typed: &str, corrected: &str) {
    record_confusion_with_weight(typed, corrected, 1);
}

/// An explicitly selected correction provides stronger evidence than retention.
pub(crate) fn record_explicit_confusion(typed: &str, corrected: &str) {
    record_confusion_with_weight(typed, corrected, 3);
}

/// Learned pairs use the same unwrapped word that the planner looks up.
pub(crate) fn correction_word(text: &str) -> String {
    let text = text.trim().to_lowercase();
    correction_body(&text)
        .trim_end_matches(|c: char| !c.is_alphanumeric() && !crate::spell::hebrew::is_mark(c))
        .to_owned()
}

fn correction_body(text: &str) -> &str {
    let language = if text.chars().any(|c| ('א'..='ת').contains(&c)) {
        crate::types::Language::Hebrew
    } else {
        crate::types::Language::English
    };
    crate::dictionary::without_word_frame(text, language)
}

fn record_confusion_with_weight(typed: &str, corrected: &str, weight: u64) {
    if !enabled() || !learnable_token(typed.trim()) || !learnable_token(corrected.trim()) {
        return;
    }
    let typed = correction_word(typed);
    let corrected = correction_word(corrected);
    if typed == corrected || !learnable_token(&typed) || !learnable_token(&corrected) {
        return;
    }
    if let Ok(mut store) = confusion_store().lock() {
        let map = store.edit();
        let now = confusion_time();
        let known = map
            .get(&typed)
            .is_some_and(|corrections| corrections.contains_key(&corrected));
        // Reclaim expired evidence before refusing a new pair at capacity.
        if !known && map.values().map(HashMap::len).sum::<usize>() >= MAX_PERSONAL_ENTRIES {
            let mut retained = 0;
            map.retain(|_, corrections| {
                corrections.retain(|_, evidence| evidence.count_at(now) != 0);
                retained += corrections.len();
                !corrections.is_empty()
            });
            if retained >= MAX_PERSONAL_ENTRIES {
                return;
            }
        }
        let evidence = map
            .entry(typed)
            .or_default()
            .entry(corrected)
            .or_insert(Confusion {
                count: 0,
                decayed_at: now,
            });
        evidence.decay(now);
        evidence.count = evidence.count.saturating_add(weight);
        mark_dirty(&CONFUSIONS_DIRTY);
    }
}

fn class_counts() -> [[u64; 3]; 2] {
    if enabled() {
        if let Ok(mut store) = confusion_store().lock() {
            return store.counts(confusion_time());
        }
    }
    [[0; 3]; 2]
}

pub(crate) fn typo_counts() -> [u64; 3] {
    class_counts()[0]
}

pub(crate) fn hebrew_typo_counts() -> [u64; 3] {
    class_counts()[1]
}

/// Undo withdraws three votes for this replacement, outweighing passive retention.
/// Deriving typo weights from these counts also weakens the rejected edit class.
pub(crate) fn reject_confusion(typed: &str, corrected: &str) {
    if !enabled() {
        return;
    }
    if let Ok(mut store) = confusion_store().lock() {
        let map = store.edit();
        if let Some(evidence) = map
            .get_mut(&correction_word(typed))
            .and_then(|inner| inner.get_mut(&correction_word(corrected)))
        {
            evidence.decay(confusion_time());
            evidence.count = evidence.count.saturating_sub(3);
            mark_dirty(&CONFUSIONS_DIRTY);
        }
    }
}

/// Look up the most common correction for `typed` from personal confusions.
/// Require two votes, twice all competing votes, and a lead of at least two.
#[cfg(test)]
pub fn personal_correction(typed: &str) -> Option<String> {
    personal_candidate(typed).map(|(word, _)| word)
}

/// Carry the decayed support advantage into the joint decision rather than
/// giving a barely eligible pair the same weight as a well-established one.
pub(crate) fn personal_candidate(typed: &str) -> Option<(String, f32)> {
    if !enabled() {
        return None;
    }
    let typed = correction_word(typed);
    let store = confusion_store().lock().ok()?;
    let inner = store.pairs.get(&typed)?;
    let now = confusion_time();
    let (best, margin) = preferred_confusion(inner, now)?;
    let lead = (4.0 + 2.0 * (margin as f32).ln()).min(12.0);
    Some((best.clone(), lead))
}

fn preferred_confusion(inner: &HashMap<String, Confusion>, now: u64) -> Option<(&String, u64)> {
    // Accumulate competing votes separately. Subtracting the winner from
    // a saturated total would give it a spurious lead on hand-edited data.
    let mut votes = inner
        .iter()
        .map(|(word, evidence)| (word, evidence.count_at(now)));
    let mut best = votes.next()?;
    let mut competing = 0u64;
    for mut pair in votes {
        if pair.1 > best.1 {
            std::mem::swap(&mut best, &mut pair);
        }
        competing = competing.saturating_add(pair.1);
    }
    let margin = best.1.saturating_sub(competing);
    (margin >= 2 && best.1 / 2 >= competing).then_some((best.0, margin))
}

/// Write confusions to disk atomically.
fn flush_confusions() -> std::io::Result<()> {
    let Some(path) = personal_path(CONFUSIONS_FILE) else {
        return Ok(());
    };
    // Clone the map while holding the lock, then release it before writing.
    let map = match confusion_store().lock() {
        Ok(store) => store.pairs.clone(),
        Err(_) => return Err(std::io::Error::other("personal confusions lock poisoned")),
    };
    let out = confusions_text(&map);
    write_private(&path, &out)
}

fn confusions_text(map: &Confusions) -> String {
    let mut total_entries = 0;
    let mut out = String::from(
        "# Personal confusion pairs: typed\\tcorrected\\tcount\\tdecayed_at (Unix seconds)\n",
    );
    for (typed, inner) in map {
        if total_entries >= MAX_PERSONAL_ENTRIES {
            break;
        }
        let mut entries: Vec<_> = inner.iter().collect();
        entries.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(b.0)));
        for (corrected, evidence) in entries {
            if total_entries >= MAX_PERSONAL_ENTRIES {
                break;
            }
            out.push_str(typed);
            out.push('\t');
            out.push_str(corrected);
            out.push('\t');
            out.push_str(&evidence.count.to_string());
            out.push('\t');
            out.push_str(&evidence.decayed_at.to_string());
            out.push('\n');
            total_entries += 1;
        }
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// Typing pattern profile (dwell times, digraph latencies)
// ─────────────────────────────────────────────────────────────────────────────

/// Do not schedule speculative work for events delivered together.
pub(crate) const MIN_PREPARATION_GAP: Duration = Duration::from_millis(2);

/// Session-only pace estimate. This controls when to spend idle CPU, never
/// which candidates may win or whether to edit. Store no additional keys.
#[derive(Clone, Default)]
struct Pace {
    interval_us: u64,
    samples: u8,
}

impl Pace {
    fn observe(&mut self, interval: Duration) {
        // Ignore key rollover, event batches and pauses. Bound the influence
        // of one interval on the exponentially weighted average.
        if !(Duration::from_millis(10)..=Duration::from_millis(400)).contains(&interval) {
            return;
        }
        let sample = interval.as_micros() as u64;
        self.interval_us = if self.samples == 0 {
            sample
        } else {
            (7 * self.interval_us + sample) / 8
        };
        self.samples = self.samples.saturating_add(1);
    }

    fn preparation_gap(&self) -> Duration {
        if self.samples < 8 {
            return MIN_PREPARATION_GAP;
        }
        Duration::from_micros(self.interval_us / 8)
            .clamp(MIN_PREPARATION_GAP, Duration::from_millis(20))
    }
}

/// In-memory typing profile: aggregated dwell times and digraph intervals.
#[derive(Default)]
struct TypingProfile {
    pace: Pace,
    /// Key -> list of dwell times (press to release) in microseconds.
    dwells: HashMap<TimingKey, VecDeque<u64>>,
    /// Digraph (prev_key, key) -> list of intervals in microseconds.
    digraphs: HashMap<(TimingKey, TimingKey), VecDeque<u64>>,
    /// Total keystrokes seen.
    total_keys: u64,
    /// Last key press time for digraph calculation.
    last_press: Option<(TimingKey, SystemTime)>,
    /// Press time by held key, for dwell calculation on release.
    presses: HashMap<TimingKey, SystemTime>,
}

impl TypingProfile {
    fn press(&mut self, key: TimingKey, time: SystemTime) {
        if let Some((previous, previous_time)) = self.last_press.take() {
            if let Ok(interval) = time.duration_since(previous_time) {
                self.pace.observe(interval);
                if interval < Duration::from_secs(1) {
                    let samples = self.digraphs.entry((previous, key)).or_default();
                    push_timing_sample(samples, interval);
                }
            }
        }
        self.last_press = Some((key, time));
        self.presses.insert(key, time);
        increment(&mut self.total_keys);
    }

    fn release(&mut self, key: TimingKey, time: SystemTime) -> bool {
        let Some(dwell) = self
            .presses
            .remove(&key)
            .and_then(|press| time.duration_since(press).ok())
            .filter(|&duration| duration <= Duration::from_secs(1))
        else {
            return false;
        };
        push_timing_sample(self.dwells.entry(key).or_default(), dwell);
        true
    }

    fn reset_context(&mut self) {
        self.pace = Pace::default();
        self.last_press = None;
        self.presses.clear();
    }
}

fn push_timing_sample(samples: &mut VecDeque<u64>, duration: Duration) {
    if samples.len() == 100 {
        samples.pop_front();
    }
    samples.push_back(duration.as_micros() as u64);
}

static PROFILE: OnceLock<Mutex<TypingProfile>> = OnceLock::new();

fn typing_profile() -> &'static Mutex<TypingProfile> {
    PROFILE.get_or_init(|| Mutex::new(TypingProfile::default()))
}

/// Separate samples at a pause or capture boundary without discarding aggregates.
pub(crate) fn reset_key_timing() {
    if let Some(profile) = PROFILE.get() {
        if let Ok(mut profile) = profile.lock() {
            profile.reset_context();
        }
    }
}

pub(crate) fn record_key_press(key: TimingKey, time: SystemTime) -> Duration {
    if let Ok(mut profile) = typing_profile().lock() {
        profile.press(key, time);
        mark_dirty(&PROFILE_DIRTY);
        profile.pace.preparation_gap()
    } else {
        MIN_PREPARATION_GAP
    }
}

pub(crate) fn record_key_release(key: TimingKey, time: SystemTime) {
    if let Ok(mut profile) = typing_profile().lock() {
        if profile.release(key, time) {
            mark_dirty(&PROFILE_DIRTY);
        }
    }
}

// Preserve the existing upper median for even sample counts.
fn median(samples: &mut [u64]) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    let middle = samples.len() / 2;
    Some(*samples.select_nth_unstable(middle).1)
}

fn flush_profile() -> std::io::Result<()> {
    use std::fmt::Write;
    let Some(path) = personal_path(PROFILE_FILE) else {
        return Ok(());
    };
    // Keep held keys and their timestamps on the capture side.
    let (total, mut dwells, mut digraphs) = {
        let profile = typing_profile()
            .lock()
            .map_err(|_| std::io::Error::other("typing profile lock poisoned"))?;
        (
            profile.total_keys,
            profile.dwells.clone(),
            profile.digraphs.clone(),
        )
    };
    let mut out = format!("# Typing profile — written by ReCast\ntotal_keys: {total}\n");
    let mut intervals: Vec<u64> = digraphs.values().flatten().copied().collect();
    if let Some(global) = median(&mut intervals) {
        writeln!(out, "global_median_interval_us: {global}").unwrap();
    }
    out.push_str("\n# Per-key median dwell (us)\n");
    for (key, samples) in &mut dwells {
        if let Some(value) = median(samples.make_contiguous()) {
            writeln!(out, "{}: {value}", key.label()).unwrap();
        }
    }
    out.push_str("\n# Per-digraph median interval (us)\n");
    for ((prev, key), samples) in &mut digraphs {
        if let Some(value) = median(samples.make_contiguous()) {
            writeln!(out, "{} {}: {value}", prev.label(), key.label()).unwrap();
        }
    }
    write_private(&path, &out)
}

/// Clear before snapshotting so changes arriving during a save remain dirty.
/// Retry transient write failures. Invalid data cannot heal on a timer:
/// wait for a new change instead of waking the writer every 30 seconds.
fn flush_if_dirty(dirty: &AtomicBool, flush: impl FnOnce() -> std::io::Result<()>) {
    if dirty.swap(false, Ordering::Relaxed) {
        if let Err(error) = flush() {
            if error.kind() != std::io::ErrorKind::InvalidData {
                mark_dirty(dirty);
            }
        }
    }
}

/// Wait for any periodic save before taking the final snapshot. Otherwise an
/// older snapshot could overwrite the final one, or exit could interrupt it.
pub(crate) fn flush_pending() {
    static WRITER: Mutex<()> = Mutex::new(());
    let _writer = crate::types::lock_forgiving(&WRITER);
    let config = Config::global();
    if config.personal_enabled {
        flush_if_dirty(&FREQ_DIRTY, flush_personal_freq);
        flush_if_dirty(&CONFUSIONS_DIRTY, flush_confusions);
        flush_if_dirty(&PROFILE_DIRTY, flush_profile);
    }
    if config.rule_stats_enabled {
        flush_if_dirty(&RULE_STATS_DIRTY, flush_rule_stats);
        flush_if_dirty(&ABSTAIN_DIRTY, flush_abstain_stats);
        flush_if_dirty(&USE_DIRTY, flush_usefulness);
    }
}

/// The dashboard handles SIGTERM itself so it can restore the terminal first.
/// Other Unix listeners receive stop requests outside the UI event loop.
#[cfg(unix)]
pub(crate) fn flush_on_stop() {
    if !enabled() && !Config::global().rule_stats_enabled {
        return;
    }
    let result = register_stop_signals(|receiver| {
        std::thread::Builder::new()
            .name("recast-shutdown".into())
            .spawn(move || {
                if let Ok(mut signals) = receiver.recv() {
                    if signals.forever().next().is_some() {
                        flush_pending();
                        std::process::exit(0);
                    }
                }
            })
            .map(drop)
    });
    if let Err(error) = result {
        eprintln!("Cannot save pending data on a stop signal: {error}");
    }
}

// Install process-wide handlers only after a worker exists to consume them.
// A failed launch must leave the OS stop behavior intact.
#[cfg(unix)]
fn register_stop_signals(
    launch: impl FnOnce(
        std::sync::mpsc::Receiver<signal_hook::iterator::Signals>,
    ) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    launch(receive)?;
    let signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT])?;
    send.send(signals)
        .map_err(|_| std::io::Error::other("shutdown worker exited"))
}

// Only the first change to each store needs to signal. The channel carries
// no text and coalesces changes while the writer waits to batch a save.
static FLUSH_WAKE: OnceLock<std::sync::mpsc::SyncSender<()>> = OnceLock::new();

fn mark_dirty(dirty: &AtomicBool) {
    if !dirty.swap(true, Ordering::Relaxed) {
        if let Some(wake) = FLUSH_WAKE.get() {
            let _ = wake.try_send(());
        }
    }
}

fn spawn_periodic_flusher() {
    let (wake, requests) = std::sync::mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("recast-personal-flush".into())
        .spawn(move || {
            while requests.recv().is_ok() {
                std::thread::sleep(FLUSH_INTERVAL);
                // Any notifications already pending belong to this snapshot.
                let _ = requests.try_recv();
                flush_pending();
            }
        })
        .is_ok()
    {
        let _ = FLUSH_WAKE.set(wake);
        // Cover changes made before the sender was published.
        if [
            &FREQ_DIRTY,
            &CONFUSIONS_DIRTY,
            &PROFILE_DIRTY,
            &RULE_STATS_DIRTY,
            &ABSTAIN_DIRTY,
            &USE_DIRTY,
        ]
        .into_iter()
        .any(|flag| flag.load(Ordering::Relaxed))
        {
            let _ = FLUSH_WAKE.get().unwrap().try_send(());
        }
    }
}

/// Initialize whichever opt-in local data stores are enabled.
pub fn init() {
    if !enabled() && !Config::global().rule_stats_enabled {
        return;
    }
    let Some(dir) = data_dir() else {
        return;
    };
    if create_private_dir(&dir).is_err() {
        return;
    }
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        if enabled() {
            personal_freq_map();
            confusion_store();
        }
        if Config::global().rule_stats_enabled {
            rule_stats();
            abstain_stats();
            usefulness();
        }
        spawn_periodic_flusher();
    });
}

thread_local! {
    static PERSONAL_SUPPRESSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Suggestion ranking runs synchronously on one worker. Scope the restriction
/// to that search, including both spellers and alternate-layout candidates.
pub(crate) fn without_personalization<T>(search: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PERSONAL_SUPPRESSED.set(self.0);
        }
    }
    let _restore = Restore(PERSONAL_SUPPRESSED.replace(true));
    search()
}

fn enabled() -> bool {
    !PERSONAL_SUPPRESSED.get() && Config::global().personal_enabled
}

/// Directory containing opt-in personal data, if this OS provides one.
pub fn data_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join(PERSONAL_DIR))
}

const PERSONAL_FILES: [&str; 6] = [
    PERSONAL_FREQ_FILE,
    CONFUSIONS_FILE,
    PROFILE_FILE,
    RULE_STATS_FILE,
    ABSTAIN_FILE,
    USEFULNESS_FILE,
];

/// Export saved files only. Read the entire allowlist before creating the
/// private destination, so a rejected link or bad source leaves no output.
/// Running instances may still have unsaved edits in memory.
pub fn export_data(destination: &std::path::Path) -> std::io::Result<usize> {
    let source = data_dir().ok_or_else(|| std::io::Error::other("No personal data directory"))?;
    let mut saved = Vec::new();
    for name in PERSONAL_FILES {
        if let Some(text) = read_private(&source.join(name))? {
            saved.push((name, text));
        }
    }
    if saved.is_empty() {
        return Ok(0);
    }
    write_export(destination, &saved)?;
    Ok(saved.len())
}

fn write_export(destination: &std::path::Path, saved: &[(&str, String)]) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    // Stage on the destination filesystem. A failed write must not leave
    // an incomplete export at the requested path or prevent a retry.
    let parent = destination
        .parent()
        .ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".recast-export-");
    #[cfg(unix)]
    builder.permissions(std::fs::Permissions::from_mode(0o700));
    let stage = builder.tempdir_in(parent)?;
    for (name, text) in saved {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(stage.path().join(name))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    // A separate exists() check would race with a concurrent exporter.
    #[cfg(unix)]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, stage.path(), CWD, destination, RenameFlags::NOREPLACE)?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide = |path: &std::path::Path| {
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        };
        let from = wide(stage.path());
        let to = wide(destination);
        // SAFETY: both NUL-terminated buffers outlive the call. MoveFileW
        // refuses an existing destination, including an empty directory.
        if unsafe { winapi::um::winbase::MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // The old temporary name is now vacant. Never clean up a new occupant.
    let _ = stage.keep();
    Ok(())
}

/// Delete only files ReCast owns after all other instances have stopped.
/// A live instance retains its loaded maps and could write deleted data back.
/// The directory removal is non-recursive, so unexpected files are preserved.
pub fn clear_data() -> Result<Option<PathBuf>, String> {
    let running = crate::instance::running_pids()
        .map_err(|error| format!("Could not verify that ReCast has stopped: {error}"))?;
    if !running.is_empty() {
        return Err("Stop ReCast first (quit it from the tray or stop its login service), then rerun --clear-personal-data. A running instance can restore deleted data from memory.".into());
    }
    let Some(dir) = data_dir() else {
        return Ok(None);
    };
    clear_dir(&dir)?;
    Ok(Some(dir))
}

fn clear_dir(dir: &std::path::Path) -> Result<(), String> {
    check_personal_directory(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let names = PERSONAL_FILES;
    for name in names {
        let path = dir.join(name);
        // Interrupted saves can leave the same private data in their snapshot.
        for path in [path.clone(), path.with_extension("txt.tmp")] {
            if let Err(error) = std::fs::remove_file(&path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("{}: {error}", path.display()));
                }
            }
        }
    }
    // The atomic writer uses a numeric ID in snapshot names. A crashed process
    // can leave those behind, so clear snapshots from previous runs as well.
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    };
    for entry in entries.into_iter().flatten() {
        let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some((stem, pid)) = name
            .strip_suffix(".tmp")
            .and_then(|name| name.rsplit_once('.'))
        else {
            continue;
        };
        let owned_snapshot = !pid.starts_with('0')
            && pid.bytes().all(|c| c.is_ascii_digit())
            && pid.parse::<u32>().is_ok_and(|pid| pid > 0)
            && names
                .iter()
                .any(|name| name.strip_suffix(".txt") == Some(stem));
        if owned_snapshot {
            let path = entry.path();
            if let Err(error) = std::fs::remove_file(&path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("{}: {error}", path.display()));
                }
            }
        }
    }
    match std::fs::remove_dir(dir) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) => {}
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    }
    Ok(())
}

fn personal_path(name: &str) -> Option<PathBuf> {
    data_dir().map(|dir| dir.join(name))
}

// Each store loads once. An unreadable file is not an empty store: flushing
// a fresh map over it would permanently discard the user's previous data.
static FAILED_LOADS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn read_personal(name: &str) -> String {
    let Some(path) = personal_path(name) else {
        return String::new();
    };
    match read_private(&path) {
        Ok(contents) => contents.unwrap_or_default(),
        Err(error) => {
            eprintln!(
                "Cannot read {}: {error}. Saving this file is disabled until restart.",
                path.display()
            );
            crate::types::lock_forgiving(&FAILED_LOADS).push(path);
            String::new()
        }
    }
}

fn read_private(path: &std::path::Path) -> std::io::Result<Option<String>> {
    if let Some(dir) = path.parent() {
        check_personal_directory(dir)?;
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    check_personal_file(&metadata)?;
    open_personal_file(path)
        .and_then(crate::settings::read_text_file)
        .map(Some)
}

// Windows junctions and other reparse points can redirect reads or deletion.
fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & winapi::um::winnt::FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

fn check_personal_file(metadata: &std::fs::Metadata) -> std::io::Result<()> {
    if is_link(metadata) || !metadata.is_file() {
        return Err(std::io::Error::other(
            "Expected a regular personal data file",
        ));
    }
    Ok(())
}

// A file can be replaced after the initial check. Reject links at open
// time and check the resulting handle before reading any personal text.
fn open_personal_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(winapi::um::winbase::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    check_personal_file(&file.metadata()?)?;
    Ok(file)
}

// A linked personal directory can point at unrelated files with the same names.
fn check_personal_directory(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_link(&metadata) || !metadata.is_dir() {
                return Err(std::io::Error::other(
                    "The personal data path must be a directory, not a link or junction",
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    check_personal_directory(path)?;
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    if crate::types::lock_forgiving(&FAILED_LOADS)
        .iter()
        .any(|failed| failed == path)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Personal data failed to load",
        ));
    }
    if let Some(dir) = path.parent() {
        create_private_dir(dir)?;
    }
    crate::settings::write_atomic(path, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exporting_aborts_on_partial_writes_and_never_replaces_an_existing_directory() {
        let parent = tempfile::tempdir().unwrap();
        let dest = parent.path().join("export");
        // A duplicate filename forces create_new to fail after a successful write.
        let files = [("freq.txt", "one".into()), ("freq.txt", "two".into())];
        assert!(write_export(&dest, &files).is_err());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
        std::fs::create_dir(&dest).unwrap();
        assert!(write_export(&dest, &files[..1]).is_err());
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
        std::fs::remove_dir(&dest).unwrap();
        write_export(&dest, &files[..1]).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("freq.txt")).unwrap(),
            "one"
        );
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_launch_failure_does_not_intercept_stop_signals() {
        use std::os::unix::process::ExitStatusExt;
        const CHILD: &str = "RECAST_TEST_STOP_LAUNCH_FAILURE";
        if std::env::var_os(CHILD).is_some() {
            let error =
                register_stop_signals(|_| Err(std::io::ErrorKind::WouldBlock.into())).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
            nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).unwrap();
            panic!("a failed launch must not consume SIGTERM");
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "personal::tests::shutdown_launch_failure_does_not_intercept_stop_signals",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(nix::libc::SIGTERM));
    }

    #[cfg(unix)]
    #[test]
    fn stopping_before_the_first_interval_saves_pending_data() {
        const CHILD: &str = "RECAST_TEST_EARLY_STOP";
        if std::env::var_os(CHILD).is_some() {
            Config::update_live(|cfg| {
                cfg.personal_enabled = true;
                cfg.rule_stats_enabled = true;
            });
            init();
            flush_on_stop();
            record_word("keyboard");
            record_explicit_confusion("hte", "the");
            let time = SystemTime::now();
            record_key_press('a'.into(), time);
            record_key_release('a'.into(), time + Duration::from_millis(42));
            record_key_press('b'.into(), time + Duration::from_millis(75));
            record_rule("spelling", false);
            record_abstain(crate::types::Abstain {
                tag: "english_no_candidate",
                lead: None,
            });
            let root = config_dir().unwrap();
            println!(
                "\nTest directory: {}",
                root.file_name().unwrap().to_str().unwrap()
            );
            nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).unwrap();
            std::thread::sleep(Duration::from_secs(5));
            panic!("stop request did not exit");
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "personal::tests::stopping_before_the_first_interval_saves_pending_data",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let name = stdout
            .lines()
            .find_map(|line| line.strip_prefix("Test directory: "))
            .unwrap();
        assert!(name.starts_with("recast-tests-") && !name.contains('/'));
        let root = std::env::temp_dir().join(name);
        let dir = root.join(PERSONAL_DIR);
        let read = |name| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        let freq = read(PERSONAL_FREQ_FILE);
        let pairs = read(CONFUSIONS_FILE);
        let profile = read(PROFILE_FILE);
        let rules = read(RULE_STATS_FILE);
        let abstains = read(ABSTAIN_FILE);
        let uses = read(USEFULNESS_FILE);
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(parse_freq_file(&freq).get("keyboard"), Some(&1));
        assert_eq!(parse_confusions_file(&pairs)["hte"]["the"].count, 3);
        assert!(profile.contains("total_keys: 2"));
        assert!(profile.contains("global_median_interval_us: 75000"));
        assert!(profile.contains("'a': 42000"));
        assert!(profile.contains("'a' 'b': 75000"));
        assert_eq!(parse_rule_stats(&rules)[2], [1, 0]);
        assert_eq!(parse_abstain_stats(&abstains)[0], [1, 0]);
        assert_eq!(parse_usefulness(&uses)[5], 1);
    }

    #[test]
    fn final_save_respects_independent_opt_ins() {
        const CHILD: &str = "RECAST_TEST_FINAL_SAVE";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "personal::tests::final_save_respects_independent_opt_ins",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let dir = data_dir().unwrap();
        flush_pending();
        assert!(!dir.exists());
        Config::update_live(|cfg| cfg.rule_stats_enabled = true);
        init();
        record_word("privateword");
        record_rule("layout", false);
        flush_pending();
        assert_eq!(parse_rule_stats(&read_personal(RULE_STATS_FILE))[0], [1, 0]);
        assert!(!dir.join(PERSONAL_FREQ_FILE).exists());
        assert!(!dir.join(CONFUSIONS_FILE).exists());
        assert!(!dir.join(PROFILE_FILE).exists());
        record_rule("layout", true);
        flush_pending();
        assert_eq!(parse_rule_stats(&read_personal(RULE_STATS_FILE))[0], [1, 1]);
        std::fs::remove_dir_all(config_dir().unwrap()).unwrap();
    }

    #[test]
    fn profile_median_matches_sorted_samples() {
        for len in 0..=100 {
            let mut samples: Vec<_> = (0..len).map(|i| (i * 47 + 5) % 13).collect();
            let observed = median(&mut samples);
            samples.sort_unstable();
            assert_eq!(observed, samples.get(samples.len() / 2).copied());
        }
    }

    #[test]
    fn pace_only_adapts_after_consistent_samples_and_resets_at_boundaries() {
        let mut profile = TypingProfile::default();
        let mut now = SystemTime::UNIX_EPOCH;
        for _ in 0..8 {
            profile.press('k'.into(), now);
            now += Duration::from_millis(80);
        }
        assert_eq!(profile.pace.preparation_gap(), MIN_PREPARATION_GAP);
        profile.press('k'.into(), now);
        for gap in [0, 1, 9, 401, 1_000] {
            now += Duration::from_millis(gap);
            profile.press('k'.into(), now);
            assert_eq!(profile.pace.preparation_gap(), Duration::from_millis(10));
        }
        for _ in 0..300 {
            profile.pace.observe(Duration::from_millis(400));
        }
        assert_eq!(profile.pace.preparation_gap(), Duration::from_millis(20));
        profile.reset_context();
        assert_eq!(profile.pace.preparation_gap(), MIN_PREPARATION_GAP);
        assert_eq!(profile.pace.samples, 0);
    }

    #[test]
    fn timing_uses_event_intervals_and_discards_pending_samples_on_reset() {
        let mut profile = TypingProfile::default();
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let at = |ms| start + Duration::from_millis(ms);
        profile.press('a'.into(), at(0));
        profile.press('b'.into(), at(40));
        assert!(profile.release('a'.into(), at(60)));
        assert_eq!(profile.dwells[&'a'.into()], [60_000]);
        assert_eq!(profile.digraphs[&('a'.into(), 'b'.into())], [40_000]);

        profile.reset_context();
        assert!(!profile.release('b'.into(), at(70)));
        profile.press('c'.into(), at(80));
        assert_eq!(profile.digraphs.len(), 1);
        assert!(!profile.release('c'.into(), at(79)));
        assert_eq!(profile.dwells.len(), 1);
        assert_eq!(profile.total_keys, 3);
    }

    #[test]
    fn correction_words_preserve_internal_punctuation_and_hebrew_marks() {
        for (text, expected) in [
            (" (Watre), ", "watre"),
            ("'teacher's'", "teacher's"),
            ("צה\"ל,", "צה\"ל"),
            ("[מִקְלֶדֶת]", "מִקְלֶדֶת"),
            ("'שלום", "'שלום"),
            ("API_URL", "api_url"),
            ("...", ""),
        ] {
            assert_eq!(correction_word(text), expected, "{text}");
        }
    }

    #[test]
    fn saved_frequencies_merge_punctuation_and_keep_identifier_characters() {
        let counts = parse_freq_file(
            "(Example!),\t2\nexample!\t3\narray[0]\t2\nbuild++?\t1\nbuild++\t2\nmultiple words\t5\n",
        );
        assert_eq!(
            counts,
            HashMap::from([
                ("example".into(), 5),
                ("array[0]".into(), 2),
                ("build++".into(), 3),
            ])
        );
    }

    #[test]
    fn personal_files_keep_the_first_data_row_with_a_utf8_bom() {
        const CHILD: &str = "RECAST_PERSONAL_BOM_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "personal::tests::personal_files_keep_the_first_data_row_with_a_utf8_bom",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }

        let dir = data_dir().unwrap();
        create_private_dir(&dir).unwrap();
        for (file, first_row) in [
            (CONFUSIONS_FILE, "legacy\tfixed\t3"),
            (RULE_STATS_FILE, "layout\t7\t2"),
            (ABSTAIN_FILE, "english_no_candidate\t4\t1"),
            (USEFULNESS_FILE, "completion_sessions\t9"),
        ] {
            std::fs::write(dir.join(file), format!("\u{feff}{first_row}\r\n")).unwrap();
        }
        assert_eq!(load_confusions()["legacy"]["fixed"].count, 3);
        assert!(CONFUSIONS_DIRTY.swap(false, Ordering::Relaxed));
        std::fs::write(dir.join(CONFUSIONS_FILE), "current\tfixed\t3\t123\n").unwrap();
        assert_eq!(load_confusions()["current"]["fixed"].count, 3);
        assert!(!CONFUSIONS_DIRTY.load(Ordering::Relaxed));
        assert_eq!(rule_stats().lock().unwrap()[0], [7, 2]);
        assert_eq!(abstain_stats().lock().unwrap()[0], [4, 1]);
        assert_eq!(usefulness().lock().unwrap()[0], 9);
        // An unreadable store must survive a later flush of the empty fallback.
        let freq = dir.join(PERSONAL_FREQ_FILE);
        std::fs::write(&freq, b"word\t4\n\xff").unwrap();
        assert!(personal_freq_map().lock().unwrap().is_empty());
        assert!(flush_personal_freq().is_err());
        FREQ_DIRTY.store(true, Ordering::Relaxed);
        flush_if_dirty(&FREQ_DIRTY, flush_personal_freq);
        assert!(!FREQ_DIRTY.load(Ordering::Relaxed));
        assert_eq!(std::fs::read(freq).unwrap(), b"word\t4\n\xff");
        flush_rule_stats().unwrap();
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn personal_saves_preserve_unrelated_symlink_targets() {
        const CHILD: &str = "RECAST_PERSONAL_SYMLINK_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "personal::tests::personal_saves_preserve_unrelated_symlink_targets",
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
        let dir = data_dir().unwrap();
        create_private_dir(&dir).unwrap();
        for (name, flush) in [
            (
                PERSONAL_FREQ_FILE,
                flush_personal_freq as fn() -> std::io::Result<()>,
            ),
            (CONFUSIONS_FILE, flush_confusions),
            (PROFILE_FILE, flush_profile),
            (RULE_STATS_FILE, flush_rule_stats),
            (ABSTAIN_FILE, flush_abstain_stats),
            (USEFULNESS_FILE, flush_usefulness),
        ] {
            let path = dir.join(name);
            let unrelated = dir.join(format!("unrelated-{name}"));
            std::fs::write(&unrelated, "keep this file\n").unwrap();
            let old_temp = path.with_extension("txt.tmp");
            std::os::unix::fs::symlink(&unrelated, &old_temp).unwrap();
            flush().unwrap();
            assert_eq!(
                std::fs::read_to_string(&unrelated).unwrap(),
                "keep this file\n"
            );
            assert!(std::fs::symlink_metadata(&old_temp)
                .unwrap()
                .file_type()
                .is_symlink());
            assert!(path.is_file());

            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&unrelated, &path).unwrap();
            // Bypass the preliminary check as if the link had just appeared.
            assert!(open_personal_file(&path).is_err());
            assert!(read_private(&path).is_err());
            assert!(flush().is_err());
            assert!(std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink());
            assert_eq!(
                std::fs::read_to_string(&unrelated).unwrap(),
                "keep this file\n"
            );
        }
        std::fs::remove_dir_all(config_dir().unwrap()).unwrap();
    }

    #[test]
    fn usefulness_counts_accept_only_known_aggregate_fields() {
        assert_eq!(parse_usefulness("completion_sessions\t8\ncompletion_accepted\t3\nprivateword\t999\ncompletion_cycle_taps\tinvalid\n"), [8, 0, 3, 0, 0, 0, 0]);
    }

    #[test]
    fn abstention_counts_keep_only_fixed_tags_and_near_counts() {
        let mut counts = [[0; 2]; ABSTAIN_TAGS.len()];
        counts[7] = [11, 3];
        let text = abstain_stats_text(counts);
        assert_eq!(parse_abstain_stats(&text), counts);
        assert!(!text.contains("privateword"));
        assert_eq!(
            parse_abstain_stats("privateword\t10\t1\njoint_intent_ambiguous\tinvalid\t1\n"),
            [[0; 2]; ABSTAIN_TAGS.len()]
        );
    }

    #[test]
    fn rule_statistics_keep_only_fixed_tags_and_counts() {
        let mut counts = [[0; 2]; RULES.len()];
        counts[0] = [7, 2];
        counts[3] = [4, 1];
        let text = rule_stats_text(counts);
        assert_eq!(parse_rule_stats(&text), counts);
        assert!(!text.contains("privateword"));
        assert_eq!(
            parse_rule_stats("privateword\t10\t1\n"),
            [[0; 2]; RULES.len()]
        );
    }

    #[test]
    fn dirty_flush_skips_clean_data_and_preserves_retries_and_new_changes() {
        let dirty = AtomicBool::new(false);
        flush_if_dirty(&dirty, || panic!("clean data must not be written"));
        dirty.store(true, Ordering::Relaxed);
        flush_if_dirty(&dirty, || Err(std::io::Error::other("save failed")));
        assert!(dirty.load(Ordering::Relaxed));
        flush_if_dirty(&dirty, || {
            dirty.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert!(
            dirty.load(Ordering::Relaxed),
            "new changes must survive a save"
        );
        flush_if_dirty(&dirty, || {
            dirty.store(true, Ordering::Relaxed);
            Err(std::io::ErrorKind::InvalidData.into())
        });
        assert!(dirty.load(Ordering::Relaxed), "a concurrent change wins");
        flush_if_dirty(&dirty, || Ok(()));
        assert!(!dirty.load(Ordering::Relaxed));
    }

    #[test]
    fn frequent_words_receive_a_larger_bounded_boost() {
        assert_eq!(boost_for_count(0), 1.0);
        assert!(boost_for_count(2) > boost_for_count(1));
        assert_eq!(boost_for_count(10), 2.0);
        assert_eq!(boost_for_count(10_000), 2.0);
    }

    #[test]
    fn personal_learning_checks_wrappers_invisible_controls_and_expanding_case() {
        for token in [
            "(WWW.example.test)",
            "[#private]",
            "secret\u{2066}value",
            "q\u{202e}ed",
            "w\u{200b}ww.test",
            "a\u{feff}b",
            "word\u{00ad}",
            &"İ".repeat(33),
        ] {
            assert!(frequency_word(token).is_none(), "{token:?}");
            assert!(parse_freq_file(&format!("{token}\t3")).is_empty());
            for pair in [format!("{token}\tword\t3"), format!("word\t{token}\t3")] {
                assert!(parse_confusions_file(&pair).is_empty(), "{token:?}");
            }
        }
        for token in ["keyboard", "שלום", "node.js", "array[0]"] {
            assert!(matches!(frequency_word(token), Some(Cow::Borrowed(_))));
        }
        assert_eq!(frequency_word("שָׁלוֹם").as_deref(), Some("שָׁלוֹם"));
        assert_eq!(frequency_word("(API_URL)").as_deref(), Some("api_url"));
    }

    #[test]
    fn personal_learning_declines_structured_and_unbounded_input() {
        for token in [
            "hello@example.test",
            "https://example.test",
            "WWW.example.test",
            "/private",
            "notes/private",
            r"C:\private",
            "#private",
            "otp=secret",
            "123-456",
            "two words",
            "one\0two",
            &"א".repeat(65),
        ] {
            assert!(frequency_word(token).is_none(), "{token:?}");
            for pair in [format!("{token}\tword\t3"), format!("word\t{token}\t3")] {
                assert!(parse_confusions_file(&pair).is_empty());
            }
        }
        for word in [
            "array[0]",
            "node.js",
            "API_URL",
            "צה״ל",
            "שלומ",
            &"a".repeat(64),
        ] {
            assert!(frequency_word(word).is_some());
        }
        assert!(parse_confusions_file("word\tother\t2\t3\textra").is_empty());
    }

    #[test]
    #[ignore = "release benchmark for a full opt-in profile"]
    fn benchmark_personal_typo_stats() {
        // Isolate the temporary opt-in and the synthetic profile from other tests.
        const CHILD: &str = "RECAST_TYPO_STATS_BENCH";
        if std::env::var_os(CHILD).is_none() {
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "personal::tests::benchmark_personal_typo_stats",
                    "--ignored",
                    "--nocapture"
                ])
                .env(CHILD, "1")
                .status()
                .unwrap()
                .success());
            return;
        }
        Config::update_live(|config| config.personal_enabled = true);
        let now = confusion_time();
        let mut store = confusion_store().lock().unwrap();
        let map = store.edit();
        for i in 0..MAX_PERSONAL_ENTRIES {
            let base = if i % 2 == 0 { 'a' } else { 'א' } as u32;
            let prefix: String = [i / 676, i / 26 % 26, i % 26]
                .into_iter()
                .map(|j| char::from_u32(base + j as u32).unwrap())
                .collect();
            let (from, to) = if i % 2 == 0 {
                ("ab", "ba")
            } else {
                ("אב", "בא")
            };
            map.insert(
                format!("{prefix}{from}"),
                HashMap::from([(
                    format!("{prefix}{to}"),
                    Confusion {
                        count: 3,
                        decayed_at: now,
                    },
                )]),
            );
        }
        drop(store);
        assert_eq!(typo_counts()[0], 7500);
        assert_eq!(hebrew_typo_counts()[0], 7500);
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box((typo_counts(), hebrew_typo_counts()));
        }
        eprintln!(
            "1,000 bilingual profile queries (5,000 pairs): {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn personal_maps_stop_at_their_documented_limit() {
        let freq: String = (0..=MAX_PERSONAL_ENTRIES)
            .map(|i| format!("word{i}\t1\n"))
            .collect();
        assert_eq!(parse_freq_file(&freq).len(), MAX_PERSONAL_ENTRIES);

        let confusions: String = (0..=MAX_PERSONAL_ENTRIES)
            .map(|i| format!("typed{i}\tcorrected{i}\t1\n"))
            .collect();
        let parsed = parse_confusions_file(&confusions);
        assert_eq!(
            parsed.values().map(HashMap::len).sum::<usize>(),
            MAX_PERSONAL_ENTRIES
        );

        let mut count = u64::MAX;
        increment(&mut count);
        assert_eq!(count, u64::MAX, "hand-edited counters must not wrap");
    }

    #[test]
    fn learned_replacements_require_a_clear_lead_over_all_alternatives() {
        let now = 100 * CONFUSION_HALF_LIFE;
        let preferred = |votes: &[(&str, u64)]| {
            let inner: HashMap<_, _> = votes
                .iter()
                .map(|(word, count)| {
                    (
                        (*word).to_owned(),
                        Confusion {
                            count: *count,
                            decayed_at: now,
                        },
                    )
                })
                .collect();
            preferred_confusion(&inner, now).map(|(word, _)| word.clone())
        };
        assert_eq!(preferred(&[("cake", 1)]), None);
        assert_eq!(preferred(&[("cake", 2)]), Some("cake".into()));
        for votes in [
            vec![("cake", 2), ("cafe", 2)],
            vec![("cake", 2), ("cafe", 1)],
            vec![("cake", 5), ("cafe", 2), ("case", 1)],
            vec![("cake", u64::MAX), ("cafe", u64::MAX)],
        ] {
            assert_eq!(preferred(&votes), None);
        }
        assert_eq!(preferred(&[("cake", 3), ("cafe", 1)]), Some("cake".into()));
        assert_eq!(preferred(&[("cake", 4), ("cafe", 2)]), Some("cake".into()));
    }

    #[test]
    fn explicit_feedback_outweighs_retention_and_undo_removes_three_votes() {
        const CHILD: &str = "RECAST_WEIGHTED_FEEDBACK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "personal::tests::explicit_feedback_outweighs_retention_and_undo_removes_three_votes",
                    "--nocapture",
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
        record_explicit_confusion("typo", "chosen");
        assert!(confusion_store().lock().unwrap().pairs.is_empty());
        Config::update_live(|config| config.personal_enabled = true);

        record_word("(Qzcustomword!)");
        record_word("qzcustomword!");
        assert_eq!(personal_count("qzcustomword"), Some(2));
        let keys: Vec<_> = "qzc!".chars().collect();
        assert_eq!(
            crate::dictionary::all_completion_candidates(
                &keys,
                Some,
                |_| false,
                crate::dictionary::Dict::new(""),
                Some(crate::types::Language::English),
                None,
            ),
            ["qzcustomword!"]
        );

        record_confusion("typo", "passive");
        assert_eq!(personal_correction("typo"), None);
        record_explicit_confusion("typo", "chosen");
        assert_eq!(personal_correction("typo").as_deref(), Some("chosen"));
        {
            let store = confusion_store().lock().unwrap();
            let map = &store.pairs;
            assert_eq!(map["typo"]["passive"].count, 1);
            assert_eq!(map["typo"]["chosen"].count, 3);
        }

        record_explicit_confusion("typo", "chosen");
        reject_confusion("typo", "chosen");
        assert_eq!(
            confusion_store().lock().unwrap().pairs["typo"]["chosen"].count,
            3
        );
        reject_confusion("typo", "chosen");
        assert_eq!(personal_correction("typo"), None);
        assert_eq!(
            confusion_store().lock().unwrap().pairs["typo"]["chosen"].count,
            0
        );
        reject_confusion("typo", "passive");
        assert_eq!(
            confusion_store().lock().unwrap().pairs["typo"]["passive"].count,
            0
        );

        confusion_store()
            .lock()
            .unwrap()
            .edit()
            .get_mut("typo")
            .unwrap()
            .get_mut("chosen")
            .unwrap()
            .count = u64::MAX;
        record_explicit_confusion("typo", "chosen");
        assert_eq!(
            confusion_store().lock().unwrap().pairs["typo"]["chosen"].count,
            u64::MAX
        );

        // Sentence punctuation must not make retained word pairs unreachable.
        for (typed, corrected, word, target) in [
            ("(watre),", "(water),", "watre", "water"),
            ("מחבש,", "מחשב,", "מחבש", "מחשב"),
        ] {
            record_confusion(typed, corrected);
            record_confusion(typed, corrected);
            assert_eq!(personal_correction(word).as_deref(), Some(target));
            reject_confusion(typed, corrected);
            assert_eq!(personal_correction(word), None);
        }

        let now = confusion_time();
        {
            let mut store = confusion_store().lock().unwrap();
            let map = store.edit();
            map.clear();
            let expired = Confusion {
                count: 1,
                decayed_at: now - CONFUSION_HALF_LIFE,
            };
            for i in 0..MAX_PERSONAL_ENTRIES - 1 {
                map.insert(format!("old{i}"), HashMap::from([("word".into(), expired)]));
            }
            map.insert(
                "still".into(),
                HashMap::from([(
                    "current".into(),
                    Confusion {
                        count: 2,
                        decayed_at: now,
                    },
                )]),
            );
        }
        record_explicit_confusion("fresh", "replacement");
        assert_eq!(personal_correction("fresh").as_deref(), Some("replacement"));
        assert_eq!(personal_correction("still").as_deref(), Some("current"));
        assert_eq!(confusion_store().lock().unwrap().pairs.len(), 2);
    }

    #[test]
    fn cached_typo_counts_follow_independent_decay_undo_and_clock_rollback() {
        let mut store = ConfusionStore::default();
        let now = 2 * CONFUSION_HALF_LIFE;
        for (before, after, count, decayed_at) in [
            ("cmoe", "come", 8, now - 100),
            ("מחבש", "מחשב", 3, now - 50),
        ] {
            store
                .edit()
                .entry(before.into())
                .or_default()
                .insert(after.into(), Confusion { count, decayed_at });
        }
        let deadline = now + CONFUSION_HALF_LIFE;
        assert_eq!(store.counts(now), [[8, 0, 0], [3, 0, 0]]);
        assert_eq!(store.counts(deadline - 101), [[8, 0, 0], [3, 0, 0]]);
        assert_eq!(store.counts(deadline - 100), [[4, 0, 0], [3, 0, 0]]);
        assert_eq!(store.counts(deadline - 50), [[4, 0, 0], [0, 0, 0]]);
        assert_eq!(store.counts(now), [[8, 0, 0], [3, 0, 0]]);
        store.edit().remove("cmoe");
        assert_eq!(store.counts(now), [[0, 0, 0], [3, 0, 0]]);
        assert_eq!(store.counts(u64::MAX), [[0; 3]; 2]);
    }

    #[test]
    fn confusion_age_survives_restarts_and_new_votes() {
        let now = 100 * CONFUSION_HALF_LIFE;
        let mut evidence = Confusion {
            count: 8,
            decayed_at: now,
        };
        assert_eq!(evidence.count_at(now - 1), 8);
        assert_eq!(evidence.count_at(now + CONFUSION_HALF_LIFE - 1), 8);
        evidence.decay(now + CONFUSION_HALF_LIFE + 10);
        assert_eq!(evidence.count, 4);
        increment(&mut evidence.count);
        assert_eq!(evidence.count_at(now + 2 * CONFUSION_HALF_LIFE), 2);
        assert_eq!(evidence.count_at(u64::MAX), 0);

        let text = format!("typo\tcake\t8\t{now}\nlegacy\tcafe\t2\ninvalid\tcafe\t2\tbad\n");
        let parsed = parse_confusions_at(&text, now + CONFUSION_HALF_LIFE);
        assert_eq!(
            parsed["legacy"]["cafe"].decayed_at,
            now + CONFUSION_HALF_LIFE
        );
        assert!(!parsed.contains_key("invalid"));
        let saved = confusions_text(&parsed);
        let reloaded = parse_confusions_at(&saved, now + 3 * CONFUSION_HALF_LIFE);
        assert_eq!(parsed, reloaded);
        assert_eq!(
            preferred_confusion(&reloaded["typo"], now + 2 * CONFUSION_HALF_LIFE)
                .map(|(word, _)| word.as_str()),
            Some("cake")
        );
        assert_eq!(
            preferred_confusion(&reloaded["typo"], now + 3 * CONFUSION_HALF_LIFE),
            None
        );
        let future = parse_confusions_at("typo\tcake\t2\t18446744073709551615", now);
        assert_eq!(future["typo"]["cake"].decayed_at, now);
    }

    #[test]
    fn personal_data_is_off_in_the_shipped_test_config() {
        assert!(!enabled());
        assert_eq!(personal_boost("privateword"), 1.0);
        assert_eq!(personal_correction("privateword"), None);
    }

    #[test]
    fn clearing_removes_only_files_owned_by_recast() {
        let unique = format!(
            "recast-personal-clear-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        create_private_dir(&dir).expect("create private test directory");
        for name in [
            PERSONAL_FREQ_FILE,
            CONFUSIONS_FILE,
            PROFILE_FILE,
            RULE_STATS_FILE,
            ABSTAIN_FILE,
            USEFULNESS_FILE,
        ] {
            let path = dir.join(name);
            write_private(&path, "sensitive\n").expect("write owned file");
            write_private(&path.with_extension("txt.tmp"), "sensitive snapshot\n")
                .expect("write interrupted save");
            for pid in [std::process::id(), u32::MAX] {
                write_private(
                    &path.with_extension(format!("{pid}.tmp")),
                    "sensitive snapshot\n",
                )
                .expect("write interrupted atomic save");
            }
        }
        let keep = [
            "keep.txt",
            "keep.txt.tmp",
            "freq.txt.tmp.backup",
            "freq.user.tmp",
            "freq.123.tmp.backup",
            "unknown.123.tmp",
            "freq.0.tmp",
            "freq.0123.tmp",
        ];
        for name in keep {
            std::fs::write(dir.join(name), "user-owned\n").expect("write unexpected file");
        }

        clear_dir(&dir).expect("clear personal data");
        for name in keep {
            assert_eq!(
                std::fs::read_to_string(dir.join(name)).expect("preserve unexpected file"),
                "user-owned\n"
            );
        }
        for name in [
            PERSONAL_FREQ_FILE,
            CONFUSIONS_FILE,
            PROFILE_FILE,
            RULE_STATS_FILE,
            ABSTAIN_FILE,
            USEFULNESS_FILE,
        ] {
            assert!(!dir.join(name).exists(), "{name} was not removed");
            assert!(
                !dir.join(name).with_extension("txt.tmp").exists(),
                "{name} snapshot was not removed"
            );
            for pid in [std::process::id(), u32::MAX] {
                assert!(
                    !dir.join(name).with_extension(format!("{pid}.tmp")).exists(),
                    "{name} atomic snapshot was not removed"
                );
            }
        }

        for name in keep {
            std::fs::remove_file(dir.join(name)).expect("remove test file");
        }
        clear_dir(&dir).expect("remove empty personal data directory");
        assert!(!dir.exists());
        clear_dir(&dir).expect("clearing missing data remains harmless");
    }

    #[cfg(unix)]
    #[test]
    fn linked_personal_directory_preserves_target_files_and_permissions() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = config_dir().unwrap().join("linked-personal-dir");
        let target = root.join("other");
        let linked = root.join("personal");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(target.join(PROFILE_FILE), "unrelated").unwrap();
        symlink(&target, &linked).unwrap();
        assert!(read_private(&linked.join(PROFILE_FILE)).is_err());
        assert!(write_private(&linked.join(PROFILE_FILE), "new profile").is_err());
        assert!(clear_dir(&linked).is_err());
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            std::fs::read_to_string(target.join(PROFILE_FILE)).unwrap(),
            "unrelated"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn personal_files_are_private_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "recast-private-file-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        create_private_dir(&dir).expect("create private test directory");
        let path = dir.join("data.txt");
        std::fs::write(&path, "old data\n").expect("write old personal file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("make old file non-private");
        write_private(&path, "private\n").expect("write private file");
        let mode = std::fs::metadata(&path)
            .expect("private file metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_file(path).expect("remove private test file");
        std::fs::remove_dir(dir).expect("remove private test directory");
    }
}
