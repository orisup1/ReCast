//! Local context likelihoods and a shared reject option for inferred edits.
//!
//! The bundled counts are measured independently of the correction corpus.
//! Scores remain policy costs, not calibrated probabilities of user intent.

use std::collections::{HashMap, VecDeque};

const MEMORY: usize = 16;
const ORDER: usize = 4;
const MIN_CONTEXT_COUNT: u32 = 4;
const SMOOTHING: f64 = 8.0;
const MAX_SUCCESSORS: usize = 4096;
// A conditional share of at least 5% permits at most twenty successors.
const MAX_PHRASE_SUCCESSORS: usize = 20;

#[derive(Clone, Copy)]
struct Model(&'static str);

impl Model {
    fn bundled() -> Self {
        Self(recast_data::INTENT)
    }

    /// Search newline-aligned bytes so a probe never slices a Hebrew character.
    fn lower_bound(self, key: &str) -> usize {
        let data = self.0;
        let bytes = data.as_bytes();
        let mut low = 0;
        let mut high = bytes.len();
        while low < high {
            let middle = low + (high - low) / 2;
            let start = bytes[low..middle]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(low, |offset| low + offset + 1);
            let end = bytes[start..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |offset| start + offset);
            let row_key = data[start..end].split('\t').next().unwrap_or_default();
            if row_key < key {
                low = end.saturating_add(1).min(bytes.len());
            } else {
                high = start;
            }
        }
        low
    }

    fn row(self, key: &str) -> Option<(u32, u32)> {
        let mut fields = self.0[self.lower_bound(key)..].lines().next()?.split('\t');
        (fields.next()? == key).then_some(())?;
        Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
    }

    fn retained(self, word: &str) -> Option<(u64, usize)> {
        if word.contains(' ') {
            return None;
        }
        let mut fields = self.0[self.lower_bound(word)..].lines().next()?.split('\t');
        (fields.next()? == word).then_some(())?;
        Some((fields.nth(2)?.parse().ok()?, fields.next()?.parse().ok()?))
    }

    fn successors(self, context: &str) -> impl Iterator<Item = (&'static str, u32, u32, u32)> {
        let prefix = format!("{context} ");
        self.0[self.lower_bound(&prefix)..]
            .lines()
            .map_while(move |row| {
                let (key, counts) = row.split_once('\t')?;
                Some((key.strip_prefix(&prefix)?, counts))
            })
            .filter_map(move |(word, counts)| {
                if word.contains(' ') {
                    return None;
                }
                let mut fields = counts.split('\t');
                let count = fields.next()?.parse().ok()?;
                // Handwritten test models use the original three-column format.
                let unigram = fields.nth(1).map_or_else(
                    || self.row(word).map_or(1, |(count, _)| count),
                    |value| value.parse().expect("prepared unigram count"),
                );
                Some((
                    word,
                    count,
                    unigram,
                    fields
                        .next()
                        .map_or(0, |v| v.parse().expect("prepared bigram count")),
                ))
            })
    }
}

#[derive(Clone, Default)]
struct Likelihood {
    conditional: f64,
    baseline: f64,
    unigram: u32,
}

/// Trusted visible words from one uninterrupted typing context. Nothing here
/// is written to disk, even when persistent personalization is enabled.
pub(crate) struct Context {
    words: VecDeque<String>,
    // Cached context counts avoid repeating their lookups for every candidate.
    suffixes: Vec<(String, u32)>,
    total: u32,
    model: Model,
    likelihoods: HashMap<&'static str, Likelihood>,
    backoff: f64,
    // Index into words, recomputed after every change to the deque.
    repeated: Repetition,
    continuations: Continuations,
    phrase_priors: HashMap<&'static str, f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Repetition {
    None,
    Unique(usize),
    Conflicting,
}

/// Find a previous occurrence of the last two or three words with a
/// consistent continuation. Prefer the longest match. Conflicting examples
/// at that length rule out guessing from a shorter, less specific match.
fn repeated_continuation(words: &VecDeque<String>) -> Repetition {
    let end = words.len();
    if end < 5 {
        return Repetition::None;
    }
    let english = words[end - 1].is_ascii();
    let start = end
        - words
            .iter()
            .rev()
            .take_while(|w| w.is_ascii() == english)
            .count();
    for length in (2..ORDER).rev() {
        let suffix = end - length;
        let mut found: Option<usize> = None;
        for next in start + length..suffix {
            if words[next - 1] != words[end - 1]
                || !(0..length - 1).all(|i| words[next - length + i] == words[suffix + i])
            {
                continue;
            }
            if found.is_some_and(|old| words[old] != words[next]) {
                return Repetition::Conflicting;
            }
            found = Some(next);
        }
        if let Some(index) = found {
            return Repetition::Unique(index);
        }
    }
    Repetition::None
}

// Only fold forms of supported verbs. Blind suffix stripping can turn a
// noun into an unrelated command. Keep the visible words intact for n-grams.
fn request_verb(word: &str) -> &str {
    match word {
        "sent" | "sends" | "sending" => "send",
        "shared" | "shares" | "sharing" => "share",
        "forwarded" | "forwards" | "forwarding" => "forward",
        "clicked" | "clicks" | "clicking" => "click",
        "followed" | "follows" | "following" => "follow",
        "attached" | "attaches" | "attaching" => "attach",
        "uploaded" | "uploads" | "uploading" => "upload",
        "downloaded" | "downloads" | "downloading" => "download",
        "opened" | "opens" | "opening" => "open",
        "saved" | "saves" | "saving" => "save",
        "closed" | "closes" | "closing" => "close",
        "gave" | "given" | "gives" | "giving" => "give",
        "made" | "makes" | "making" => "make",
        "took" | "taken" | "takes" | "taking" => "take",
        "booked" | "booking" => "book",
        "scheduled" | "scheduling" => "schedule",
        "joined" | "joining" => "join",
        "started" | "starting" => "start",
        "played" | "playing" => "play",
        "reads" | "reading" => "read",
        "wrote" | "written" | "writes" | "writing" => "write",
        "checked" | "checks" | "checking" => "check",
        "שלחי" | "שלחו" | "שלחת" | "שלחתי" | "שלחנו" | "שלחה" | "שלחתם" | "שלחתן" | "שולח"
        | "שולחת" | "שולחים" | "שולחות" | "אשלח" | "נשלח" | "תשלח" | "תשלחי" | "תשלחו" | "ישלח"
        | "ישלחו" | "לשלוח" => "שלח",
        "קבעתי" | "קבענו" | "קבעת" | "תקבע" | "תקבעי" | "אקבע" => {
            "לקבוע"
        }
        _ => word,
    }
}

#[derive(Clone, Copy, Default)]
enum Determiner {
    #[default]
    Any,
    Singular,
    ArticleVowel,
    ArticleConsonant,
    Plural,
    Definite,
}

#[derive(Clone, Copy, Default)]
struct Continuations {
    targets: &'static [&'static str],
    determiner: Determiner,
}

impl Continuations {
    fn supports(self, word: &str) -> bool {
        let Some(first) = self.targets.first() else {
            return false;
        };
        if first.is_ascii() != word.is_ascii() {
            return false;
        }
        // Try the whole noun first. The first ה of הודעות belongs to the
        // noun itself, while ההודעות also has a definite article.
        if !matches!(self.determiner, Determiner::Definite) && self.supports_noun(word) {
            return true;
        }
        matches!(self.determiner, Determiner::Any | Determiner::Definite)
            && word
                .strip_prefix('ה')
                .is_some_and(|noun| self.supports_noun(noun))
    }

    fn supports_noun(self, word: &str) -> bool {
        // Only score forms already admitted by the spelling search.
        let singular = match word {
            "addresses" => "address",
            "inboxes" => "inbox",
            "קישורים" => "קישור",
            "הודעות" => "הודעה",
            "תמונות" => "תמונה",
            "כתובות" => "כתובת",
            "מספרים" => "מספר",
            "קבצים" => "קובץ",
            "מסמכים" => "מסמך",
            "מיילים" => "מייל",
            "סרטונים" => "סרטון",
            "פגישות" => "פגישה",
            "שיחות" => "שיחה",
            "תורים" => "תור",
            "numbers" | "pictures" | "invitations" | "reports" | "attachments" | "links"
            | "files" | "emails" | "messages" | "photos" | "documents" | "windows" | "tabs"
            | "tickets" | "meetings" | "calls" | "fields" | "forms" | "books" | "games"
            | "cards" | "rooms" | "flights" | "tables" | "payments" | "changes" | "decisions"
            | "minutes" | "chances" | "calendars" | "breaks" => &word[..word.len() - 1],
            _ => word,
        };
        let plural = singular != word || word == "details";
        match self.determiner {
            Determiner::Singular | Determiner::ArticleVowel | Determiner::ArticleConsonant
                if plural =>
            {
                false
            }
            // These closed noun lists contain no silent-h or initial /juː/ exceptions.
            Determiner::ArticleVowel if !word.starts_with(['a', 'e', 'i', 'o', 'u']) => false,
            Determiner::ArticleConsonant if word.starts_with(['a', 'e', 'i', 'o', 'u']) => false,
            Determiner::Plural if !plural => false,
            _ => self.targets.contains(&singular),
        }
    }
}

/// Conversational cues complement the news corpus. Match only a contiguous
/// suffix, including the recipient and article in requests like "send me the".
/// These are possible next words, never replacements for a particular typo.
fn conversational_targets(words: &VecDeque<String>) -> Continuations {
    let Some(previous) = words.back() else {
        return Continuations::default();
    };
    let mut recent = words
        .iter()
        .rev()
        .take_while(|word| word.is_ascii() == previous.is_ascii())
        .map(String::as_str);
    let mut request = recent.clone().peekable();
    let last = recent.next().unwrap_or_default();
    let middle = recent.next().unwrap_or_default();
    let first = recent.next().unwrap_or_default();
    let exact: &[&str] = match (first, middle, last) {
        (_, "let", "me" | "us") => &["know", "check", "see"],
        (_, "get", "in") => &["touch"],
        (_, "on", "my" | "your" | "our") => &["way"],
        (_, "talk", "to") => &["you"],
        (_, "see", "you") => &["soon", "tomorrow", "later", "tonight"],
        (_, "looking", "forward") => &["to"],
        (_, "as", "soon") => &["as"],
        ("end" | "rest", "of", "the") => &["day", "week", "month", "year"],
        (_, "תודה", "על") => &["העזרה", "העדכון", "התשובה"],
        (_, "מה", "אתה") => &["אומר", "רוצה"],
        (_, "מה", "את") => &["אומרת", "רוצה"],
        (_, "מה", "אתם") => &["אומרים", "רוצים"],
        (_, "אני", "בדרך") => &["הביתה", "אליך", "אלייך"],
        (_, _, "video") => &["call", "game", "chat"],
        (_, _, "credit" | "debit" | "gift") => &["card"],
        (_, _, "phone") => &["number", "call"],
        (_, _, "coffee") => &["break", "shop"],
        (_, _, "due" | "birth") => &["date"],
        (_, _, "pull") => &["request"],
        (_, _, "error") => &["message", "code"],
        (_, _, "שיחת") => &["טלפון", "וידאו"],
        (_, _, "כרטיס") => &["אשראי", "טיסה"],
        (_, _, "תחנת") => &["רכבת", "אוטובוס"],
        (_, _, "כתובת") => &["מייל", "דואר"],
        (_, _, "ארוחת") => &["בוקר", "צהריים", "ערב"],
        (_, _, "שדה") => &["תעופה"],
        (_, _, "מחר") => &["בבוקר", "בערב", "בצהריים"],
        (_, _, "שיהיה") => &["בהצלחה", "יום", "שבוע"],
        ("fill" | "filled" | "filling", "in", "the" | "this" | "that") => {
            return Continuations {
                targets: &["field", "form"],
                determiner: if last == "the" {
                    Determiner::Any
                } else {
                    Determiner::Singular
                },
            };
        }
        (_, _, "required" | "empty" | "input" | "soccer" | "football") => &["field"],
        _ => &[],
    };
    if !exact.is_empty() {
        return Continuations {
            targets: exact,
            ..Default::default()
        };
    }
    // Parse from the object backwards. Consume at most one modifier,
    // one determiner and one recipient, in that order. Never skip an
    // arbitrary intervening word or a negation.
    let modifier = request.next_if(|word| {
        matches!(
            *word,
            "latest"
                | "new"
                | "updated"
                | "original"
                | "correct"
                | "direct"
                | "final"
                | "missing"
                | "previous"
        )
    });
    // In "checked her mail" her is possessive. In "sent her the link"
    // the article is consumed first, leaving her as the recipient.
    let determiner = request.next_if(|word| {
        matches!(
            *word,
            "a" | "an"
                | "the"
                | "my"
                | "his"
                | "her"
                | "your"
                | "our"
                | "their"
                | "this"
                | "that"
                | "these"
                | "those"
                | "both"
                | "some"
                | "את"
        )
    });
    if modifier.is_some() && determiner.is_none() {
        return Continuations::default();
    }
    let indirect = request
        .next_if(|word| {
            matches!(
                *word,
                "me" | "you"
                    | "us"
                    | "him"
                    | "her"
                    | "them"
                    | "לי"
                    | "לך"
                    | "לנו"
                    | "לו"
                    | "לה"
                    | "לכם"
                    | "לכן"
                    | "להם"
                    | "להן"
            )
        })
        .is_some();
    let anchor = request_verb(request.next().unwrap_or_default());
    let targets: &[&str] = match anchor {
        "share" | "נקבע" if indirect => &[],
        "send" | "share" | "forward" => &[
            "link",
            "file",
            "email",
            "message",
            "photo",
            "details",
            "address",
            "document",
            "number",
            "picture",
            "invitation",
            "report",
            "attachment",
        ],
        "fill" | "filled" | "filling" if !indirect => &["field", "form"],
        "click" | "follow" if !indirect => &["link"],
        "attach" | "upload" | "download" if !indirect => &["file", "photo", "document"],
        "open" | "save" | "close" if !indirect => &["file", "window", "document", "tab"],
        "give" => &["call", "minute", "chance"],
        "make" if !indirect => &["call", "payment", "decision", "change"],
        "take" if !indirect => &["look", "break", "photo", "care"],
        "book" => &["flight", "room", "table", "ticket"],
        "schedule" | "join" | "start" if !indirect => &["meeting", "call"],
        "play" if !indirect => &["game", "music", "video"],
        "read" | "write" => &["book", "email", "message", "code"],
        "check" if !indirect => &["mail", "email", "inbox", "calendar"],
        "שלח" => &[
            "קישור",
            "הודעה",
            "תמונה",
            "כתובת",
            "מספר",
            "קובץ",
            "מסמך",
            "מייל",
            "סרטון",
        ],
        "לקבוע" | "נקבע" => &["פגישה", "שיחה", "תור"],
        _ => &[],
    };
    Continuations {
        targets,
        determiner: match determiner {
            Some("a") if modifier.is_none() => Determiner::ArticleConsonant,
            Some("an") if modifier.is_none() => Determiner::ArticleVowel,
            Some("a" | "an" | "this" | "that") => Determiner::Singular,
            Some("both" | "those" | "these") => Determiner::Plural,
            Some("את") => Determiner::Definite,
            _ => Determiner::Any,
        },
    }
}

impl Default for Context {
    fn default() -> Self {
        Self {
            words: VecDeque::new(),
            suffixes: Vec::new(),
            total: 0,
            model: Model::bundled(),
            likelihoods: HashMap::new(),
            backoff: 1.0,
            repeated: Repetition::None,
            continuations: Continuations::default(),
            phrase_priors: HashMap::new(),
        }
    }
}

impl Context {
    pub(crate) fn previous_word(&self) -> Option<&str> {
        self.words.back().map(String::as_str)
    }

    pub(crate) fn empty_like(&self) -> Self {
        Self {
            model: self.model,
            ..Self::default()
        }
    }

    // Advancing recomputes every derived table. Only the visible words and
    // model survive, even while a worker owns the previous distribution.
    pub(crate) fn advanced(&self, word: String) -> Self {
        let mut next = self.empty_like();
        next.words = self.words.clone();
        next.observe(word);
        next
    }

    pub(crate) fn clear(&mut self) {
        self.words.clear();
        self.repeated = Repetition::None;
        self.continuations = Continuations::default();
        self.suffixes.clear();
        self.total = 0;
        self.likelihoods.clear();
        self.backoff = 1.0;
        self.phrase_priors.clear();
    }

    pub(crate) fn observe(&mut self, word: String) {
        if self.words.len() == MEMORY {
            self.words.pop_front();
        }
        self.words.push_back(word);
        self.suffixes.clear();
        self.total = 0;
        let last = self.words.back().expect("a word was appended");
        let english = last.is_ascii();
        if let Some((count, total)) = self.model.row(last) {
            self.total = total;
            if count >= MIN_CONTEXT_COUNT {
                self.suffixes.push((last.clone(), count));
            }
        }
        let mut bytes = last.len();
        for length in 2..=self.words.len().min(ORDER - 1) {
            let start = self.words.len() - length;
            let first = &self.words[start];
            if first.is_ascii() != english {
                break;
            }
            bytes += first.len() + 1;
            let mut key = String::with_capacity(bytes);
            key.push_str(first);
            for word in self.words.range(start + 1..) {
                key.push(' ');
                key.push_str(word);
            }
            if let Some((count, _)) = self.model.row(&key) {
                if count >= MIN_CONTEXT_COUNT {
                    self.suffixes.push((key, count));
                }
            }
        }
        self.repeated = repeated_continuation(&self.words);
        self.continuations = conversational_targets(&self.words);
        self.prepare_phrase_priors();
        self.prepare_factors();
    }

    /// Cache the small build-time-filtered successor range once per word.
    /// No full-table startup parsing or candidate-time corpus searches are needed.
    fn prepare_phrase_priors(&mut self) {
        self.phrase_priors.clear();
        let Some(previous) = self.words.back() else {
            return;
        };
        let phrases = Model(recast_data::OFFER_PHRASES);
        let prefix = format!("{previous} ");
        for row in phrases.0[phrases.lower_bound(&prefix)..].lines() {
            let Some((key, weight)) = row.split_once('\t') else {
                break;
            };
            let Some(word) = key.strip_prefix(&prefix) else {
                break;
            };
            if let Ok(weight) = weight.parse() {
                self.phrase_priors.insert(word, weight);
            }
            if self.phrase_priors.len() > MAX_PHRASE_SUCCESSORS {
                self.phrase_priors.clear();
                return;
            }
        }
    }

    pub(crate) fn has_continuations(&self) -> bool {
        !self.continuations.targets.is_empty()
    }

    pub(crate) fn supports_continuation(&self, word: &str) -> bool {
        self.continuations.supports(word)
    }

    /// Prefer an eligible continuation or a nearby content word when the
    /// measured model is neutral. Never multiply correlated evidence.
    pub(crate) fn refine(&self, word: &str, weight: f64) -> f64 {
        if self.continuations.supports(word) {
            return weight.max(2.0);
        }
        self.refine_repetition(word, weight)
    }

    pub(crate) fn refine_repetition(&self, word: &str, weight: f64) -> f64 {
        if weight != 1.0 || self.words.len() < 2 || word.chars().take(4).count() < 4 {
            return weight;
        }
        // A repeated phrase is more specific than a recent mention.
        // Don't boost competing words merely because both appeared nearby.
        match self.repeated {
            Repetition::Conflicting => return weight,
            Repetition::Unique(next) if self.words[next] != word => return weight,
            _ => {}
        }
        // An immediate repetition is often a restart. Stop at a language
        // boundary and don't treat common function words as topic evidence.
        let distance = self
            .words
            .iter()
            .rev()
            .take_while(|earlier| earlier.is_ascii() == word.is_ascii())
            .position(|earlier| earlier == word);
        let Some(distance @ 1..) = distance else {
            return weight;
        };
        let freq = if word.is_ascii() {
            crate::dictionary::en_freq()
        } else {
            crate::dictionary::he_freq()
        };
        if freq.rank(word).is_none_or(|rank| rank <= 250) {
            return weight;
        }
        if matches!(self.repeated, Repetition::Unique(_)) {
            return 1.5;
        }
        // At most five cost points, falling to two at the memory boundary.
        if distance <= 6 {
            1.28
        } else {
            1.10
        }
    }

    /// A bounded previous-word prior, independent of longer-context factors.
    /// Automatic rewriting intentionally keeps its existing evidence policy.
    pub(crate) fn phrase_prior(&self, word: &str) -> f64 {
        self.phrase_priors.get(word).copied().unwrap_or(1.0)
    }

    /// Cache the conditional distribution once per committed word. Candidate
    /// search then needs one hash lookup rather than several binary searches
    /// and temporary strings for every possible typo alignment. Compare with
    /// the one-word distribution so longer history adds only new evidence to
    /// the phrase priors that already use the previous word.
    fn prepare_factors(&mut self) {
        self.likelihoods.clear();
        self.backoff = 1.0;
        // Empty longer histories are neutral. Avoid preparing a potentially
        // large one-word distribution when it would only be divided by itself.
        if self.total == 0
            || !self
                .suffixes
                .iter()
                .any(|(key, _)| key.contains(' ') && self.model.successors(key).next().is_some())
        {
            return;
        }
        let mut baseline_backoff = 1.0;
        let mut sparse = None;
        let mut vocabulary = 0;
        for (index, (context, total)) in self.suffixes.iter().enumerate() {
            let denominator = f64::from(*total) + SMOOTHING;
            // Bundled unigrams carry the exact mass surviving pruning. A
            // custom model without this column follows the dense path below.
            if index == 0 {
                if let Some((mass, size)) = self.model.retained(context) {
                    if size > MAX_SUCCESSORS {
                        return;
                    }
                    sparse = Some(denominator);
                    vocabulary = size;
                    baseline_backoff = 1.0 - mass as f64 / denominator;
                    self.backoff = baseline_backoff;
                    continue;
                }
            }
            let successors: Vec<_> = self
                .model
                .successors(context)
                .take(MAX_SUCCESSORS + 1)
                .collect();
            if successors.len() > MAX_SUCCESSORS {
                self.likelihoods.clear();
                self.backoff = 1.0;
                return;
            }
            let retained: u64 = successors
                .iter()
                .map(|(_, count, _, _)| u64::from(*count))
                .sum();
            // Counts omitted by pruning (and sentence-final contexts) carry
            // no evidence about the next word. Return their probability mass
            // to the shorter context instead of treating it as negative evidence.
            let discount = 1.0 - retained as f64 / denominator;
            self.backoff *= discount;
            for likelihood in self.likelihoods.values_mut() {
                likelihood.conditional *= discount;
            }
            for (word, count, unigram, bigram) in successors {
                let likelihood = self.likelihoods.entry(word).or_insert_with(|| {
                    if sparse.is_none() || bigram == 0 {
                        vocabulary += 1;
                    }
                    // A newly encountered word has so far received only
                    // discounted baseline evidence, including shorter orders.
                    let baseline = sparse.map_or(0.0, |d| f64::from(bigram) / d);
                    Likelihood {
                        baseline,
                        conditional: baseline * (self.backoff / baseline_backoff),
                        unigram,
                    }
                });
                likelihood.conditional += f64::from(count) / denominator;
                if vocabulary > MAX_SUCCESSORS {
                    break;
                }
            }
            if vocabulary > MAX_SUCCESSORS {
                // Fall back uniformly instead of biasing a truncated vocabulary.
                self.likelihoods.clear();
                self.backoff = 1.0;
                return;
            }
            if index == 0 {
                baseline_backoff = self.backoff;
                for likelihood in self.likelihoods.values_mut() {
                    likelihood.baseline = likelihood.conditional;
                }
            }
        }
        for likelihood in self.likelihoods.values_mut() {
            let prior = f64::from(likelihood.unigram) / f64::from(self.total);
            likelihood.conditional += self.backoff * prior;
            likelihood.baseline += baseline_backoff * prior;
        }
        self.backoff = (self.backoff / baseline_backoff).clamp(0.25, 8.0);
    }

    /// Smoothed likelihood relative to the one-word context. Sparse histories
    /// back off without duplicating or suppressing the existing phrase priors.
    pub(crate) fn factor(&self, word: &str) -> f64 {
        if self.total == 0
            || self
                .previous_word()
                .is_none_or(|last| last.is_ascii() != word.is_ascii())
            || !self.suffixes.iter().any(|(key, _)| key.contains(' '))
        {
            return 1.0;
        }
        self.likelihoods
            .get(word)
            .map_or(self.backoff, |likelihood| {
                (likelihood.conditional / likelihood.baseline).clamp(0.25, 8.0)
            })
    }

    #[cfg(test)]
    pub(crate) fn with_model(data: &'static str) -> Self {
        Self {
            model: Model(data),
            ..Self::default()
        }
    }
}

/// Calibration overrides exist only in the test binary.
#[inline]
pub(crate) fn threshold(gate: &str, default: f32) -> f32 {
    #[cfg(test)]
    return crate::dictionary::calibration::threshold(gate, default);
    #[cfg(not(test))]
    {
        let _ = gate;
        default
    }
}

/// Select only a finite winner with the required lead over every alternative.
/// Callers include keeping the original as an ordinary candidate at index zero.
pub(crate) fn select(scores: &[f32], minimum_lead: f32) -> Option<usize> {
    if scores.len() < 2 || scores.iter().any(|score| !score.is_finite()) {
        return None;
    }
    let (winner, best) = scores
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.total_cmp(b))?;
    scores
        .iter()
        .enumerate()
        .all(|(index, score)| index == winner || score - best >= minimum_lead)
        .then_some(winner)
}

/// Preserve each model's measured cost margin when comparing actions across
/// languages. The cap prevents a single heuristic from overwhelming feedback.
pub(crate) fn normalized_lead(scores: &[f32], winner: usize, minimum_lead: f32) -> f32 {
    let Some(best) = scores.get(winner) else {
        return 0.0;
    };
    let margin = scores
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != winner)
        .map(|(_, score)| score - best)
        .fold(f32::INFINITY, f32::min);
    (4.0 * margin / minimum_lead).clamp(0.0, 16.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "at\t100\t1000\nat the\t100\t100\nat the bank\t12\t100\nband\t20\t1000\nbank\t20\t1000\njoined\t100\t1000\njoined the\t100\t100\njoined the band\t12\t100\nthe\t100\t1000\nthe band\t12\t100\nthe bank\t12\t100\n";

    #[test]
    fn repeated_phrases_use_longest_consistent_same_language_match() {
        let recall = |text: &str| {
            let words = text.split_whitespace().map(String::from).collect();
            repeated_continuation(&words)
        };
        assert_eq!(
            recall("we need a link they need a file we need a"),
            Repetition::Unique(3)
        );
        assert_eq!(
            recall("need a link need a file need a"),
            Repetition::Conflicting
        );
        assert_eq!(recall("need a link שלום need a"), Repetition::None);
        assert_eq!(recall("one two one two"), Repetition::None);
        let mut c = Context::default();
        for word in "we need a link and we need a".split_whitespace() {
            c.observe(word.into());
        }
        assert!(c.refine("link", 1.0) > 1.4);
        for _ in 0..MEMORY {
            c.observe("unused".into());
        }
        assert_eq!(c.refine("link", 1.0), 1.0);
        c.clear();
        assert_eq!(c.repeated, Repetition::None);
    }

    #[test]
    fn request_agreement_respects_number_and_hebrew_definite_objects() {
        let supports = |text: &str, target: &str| {
            let words = text.split_whitespace().map(String::from).collect();
            conversational_targets(&words).supports(target)
        };
        assert!(supports("sent us those", "files"));
        assert!(!supports("sent us those", "file"));
        assert!(!supports("send a new", "links"));
        assert!(supports("שלחתי לך את", "הקבצים"));
        assert!(supports("שלחו לי את", "ההודעה"));
        assert!(!supports("שלחו לי את", "הודעה"));
        assert!(supports("שלחו לי", "הודעה"));
        assert!(supports("שולחת לכם", "הודעות"));
        assert!(supports("שולחת לכם את", "ההודעות"));
        assert!(!supports("שולחת לכם את", "הודעות"));
        assert!(supports("book both", "tables"));
        assert!(supports("check those", "inboxes"));
        assert!(!supports("made this", "decisions"));
        assert!(supports("send me an", "address"));
        assert!(!supports("send me a", "email"));
        assert!(!supports("send me an", "link"));
        assert!(supports("send me an updated", "link"));
        assert!(!supports("send me the", "הfile"));
        assert!(!supports("send לי", "files"));
        assert!(!supports("sent me the wrong", "link"));
        assert!(!supports("sent me the", "line"));
    }

    #[test]
    fn delivery_nouns_respect_agreement_and_language_boundaries() {
        let supports = |phrase: &str, word: &str| {
            let words = phrase.split_whitespace().map(str::to_owned).collect();
            conversational_targets(&words).supports(word)
        };
        for noun in [
            "document",
            "number",
            "picture",
            "invitation",
            "report",
            "attachment",
        ] {
            assert!(supports("send me the", noun));
            assert!(!supports("sent them both", noun));
            assert!(supports("sent them both", &format!("{noun}s")));
            assert!(!supports("sent them one unrelated", noun));
            assert!(!supports("שלחי לי", noun));
        }
        for noun in ["מסמך", "מסמכים", "מייל", "מיילים", "סרטון", "סרטונים"]
        {
            assert!(supports("שלחו לי", noun));
            assert!(supports("שלחו לי את", &format!("ה{noun}")));
            assert!(!supports("שלחו לי את", noun));
            assert!(!supports("send me the", noun));
        }
        assert!(!supports("send an", "report"));
        assert!(!supports("send a", "attachment"));
        assert!(!supports("check my", "attachment"));
    }

    #[test]
    fn longer_context_distinguishes_the_same_prefix_and_previous_word() {
        let mut context = Context::with_model(MODEL);
        for word in ["at", "the"] {
            context.observe(word.into());
        }
        assert!((context.factor("bank") - 1.7660818713450293).abs() < 1e-9);
        assert!(context.factor("bank") > context.factor("band"));
        context.clear();
        for word in ["joined", "the"] {
            context.observe(word.into());
        }
        assert!(context.factor("band") > context.factor("bank"));
        assert!(context.factor("bank") < 1.0);
        context.clear();
        assert_eq!(context.factor("bank"), 1.0);
    }

    #[test]
    fn four_grams_distinguish_contexts_with_the_same_last_two_words() {
        let model = concat!(
            "band\t20\t1000\nbank\t20\t1000\nby\t100\t1000\nby the\t100\t100\n",
            "by the band\t12\t100\nby the bank\t12\t100\n",
            "music\t100\t1000\nmusic by\t100\t100\nmusic by the\t100\t100\n",
            "music by the band\t12\t100\nstopped\t100\t1000\nstopped by\t100\t100\n",
            "stopped by the\t100\t100\nstopped by the bank\t12\t100\n",
            "the\t100\t1000\nthe band\t12\t100\nthe bank\t12\t100\n",
        );
        let mut context = Context::with_model(model);
        for word in ["stopped", "by", "the"] {
            context.observe(word.into());
        }
        assert!(context.factor("bank") > context.factor("band"));
        context.clear();
        for word in ["music", "by", "the"] {
            context.observe(word.into());
        }
        assert!(context.factor("band") > context.factor("bank"));
    }

    #[test]
    fn memory_and_sparse_evidence_are_bounded() {
        let mut context = Context::with_model(MODEL);
        for _ in 0..100 {
            context.observe("unknown".into());
        }
        assert_eq!(context.words.len(), MEMORY);
        assert_eq!(context.factor("bank"), 1.0);
        context.observe("שלום".into());
        assert_eq!(context.factor("bank"), 1.0);
    }

    #[test]
    fn offer_phrase_table_preserves_raw_lexical_trust_and_evidence_thresholds() {
        use std::collections::HashSet;

        let mut allowed = HashSet::new();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for language in ["en", "he"] {
            // Read raw fixtures at test time to avoid embedding another copy
            // of both dictionaries. Only the top 20,000 entries can qualify.
            let frequency =
                std::fs::read_to_string(root.join(format!("{language}_freq.txt"))).unwrap();
            let mut candidates: HashSet<_> = frequency
                .lines()
                .take(20_000)
                .map(str::to_lowercase)
                .filter(|word| (2..=20).contains(&word.chars().count()))
                .collect();
            let dictionary =
                std::fs::read_to_string(root.join(format!("{language}_dict.txt"))).unwrap();
            allowed.extend(
                dictionary
                    .to_lowercase()
                    .lines()
                    .filter_map(|word| candidates.take(word)),
            );
        }
        // Runtime typing blobs accept these quote-stripped aliases. They must
        // not inherit their earlier, quoted frequency entries' phrase trust.
        for word in ["argo", "nt"] {
            assert!(crate::dictionary::en_dict().contains(word));
            assert!(crate::dictionary::en_freq().rank(word).unwrap() < 20_000);
            assert!(!allowed.contains(word));
        }
        assert!(crate::dictionary::en_dict().contains("kubectl"));
        assert!(
            !allowed.contains("kubectl"),
            "technical additions are not public phrase trust"
        );
        for word in ["spunk", "המשרדים"] {
            assert!(
                !allowed.contains(word),
                "raw zero-based rank 20,000 is excluded"
            );
        }

        let model = Model::bundled();
        let table = recast_data::OFFER_PHRASES;
        let mut actual = HashMap::new();
        let mut successors = HashMap::<_, usize>::new();
        let mut previous_key = "";
        for row in table.lines() {
            let (key, weight) = row.split_once('\t').unwrap();
            assert!(
                previous_key < key,
                "offer table must remain sorted and unique"
            );
            previous_key = key;
            let (previous, next) = key.split_once(' ').unwrap();
            assert!(allowed.contains(previous) && allowed.contains(next));
            let (count, previous_count) = model.row(key).unwrap();
            let (_, total) = model.row(previous).unwrap();
            let (next_count, _) = model.row(next).unwrap();
            assert!(count >= 5);
            assert!(f64::from(count) / f64::from(previous_count) >= 0.05);
            let association = f64::from(count) * f64::from(total)
                / (f64::from(previous_count) * f64::from(next_count));
            assert!(association >= 3.0);
            let weight: f64 = weight.parse().unwrap();
            assert_eq!(weight, (1.0 + association.log2()).min(4.0));
            assert!(actual.insert(key, weight).is_none());
            *successors.entry(previous).or_default() += 1;
        }
        assert_eq!(actual.len(), 1537);
        assert!(successors
            .values()
            .all(|&count| count <= MAX_PHRASE_SUCCESSORS));
        // Each rejected pair meets the other evidence thresholds. Their true
        // corpus counts exercise count, conditional share, association and rank.
        for pair in ["accounted for", "about an", "above the", "acquiring an"] {
            assert!(!actual.contains_key(pair), "ineligible pair: {pair}");
        }
        for (previous, next) in [("worry", "about"), ("work", "together"), ("very", "well")] {
            let mut context = Context::default();
            context.observe(previous.into());
            assert_eq!(
                context.phrase_prior(next),
                actual[&*format!("{previous} {next}")]
            );
            assert!(context.phrase_prior(next) > 1.0);
            assert_eq!(context.factor(next), 1.0);
            context.observe("unmeasuredword".into());
            assert_eq!(context.phrase_prior(next), 1.0);
            context.clear();
            assert!(context.phrase_priors.is_empty());
        }
    }

    #[test]
    fn unretained_continuations_leave_shorter_context_evidence_intact() {
        for [earlier, shared, last, favored, other] in [
            ["earlier", "shared", "context", "bank", "band"],
            ["קודם", "משותף", "הקשר", "בנק", "להקה"],
        ] {
            let mut rows = vec![
                format!("{earlier}\t100\t1000"),
                format!("{shared}\t100\t1000"),
                format!("{last}\t100\t1000"),
                format!("{favored}\t20\t1000"),
                format!("{other}\t20\t1000"),
                format!("{earlier} {shared}\t8\t100"),
                format!("{earlier} {shared} {last}\t4\t8"),
                format!("{shared} {last}\t16\t100"),
                format!("{shared} {last} {favored}\t12\t16"),
                format!("{last} {favored}\t12\t100"),
                format!("{last} {other}\t12\t100"),
            ];
            rows.sort_unstable();
            let model = Box::leak(rows.join("\n").into_boxed_str());
            let mut shorter = Context::with_model(model);
            for word in [shared, last] {
                shorter.observe(word.into());
            }
            let mut longer = Context::with_model(model);
            for word in [earlier, shared, last] {
                longer.observe(word.into());
            }
            assert!(shorter.factor(favored) > shorter.factor(other));
            for word in [favored, other, "unknown", "אלמוני"] {
                assert_eq!(longer.factor(word), shorter.factor(word), "{word}");
            }
        }
    }

    #[test]
    fn longer_history_without_retained_successors_is_neutral() {
        let model = "a\t100\t1000\na b\t8\t100\nb\t100\t1000\nb c\t20\t100\nb d\t20\t100\nc\t100\t1000\nd\t100\t1000\n";
        let mut context = Context::with_model(model);
        for word in ["a", "b"] {
            context.observe(word.into());
        }
        for word in ["c", "d", "unseen"] {
            assert_eq!(context.factor(word), 1.0, "{word}");
        }
    }

    #[test]
    fn interpolation_returns_pruned_mass_to_the_shorter_distribution() {
        let model = "a\t100\t1000\na b\t8\t100\na b c\t4\t8\nb\t100\t1000\nb c\t20\t100\nb d\t20\t100\nc\t100\t1000\nd\t100\t1000\n";
        let mut context = Context::with_model(model);
        for word in ["a", "b"] {
            context.observe(word.into());
        }
        // Only four of the eight continuations survived pruning. Along with
        // eight smoothing counts, the missing four back off: 12 / 16, not 8 / 16.
        let baseline = 20.0 / 108.0 + (68.0 / 108.0) * 0.1;
        assert!((context.factor("c") - (0.75 * baseline + 0.25) / baseline).abs() < 1e-9);
        assert!((context.factor("d") - 0.75).abs() < 1e-9);
        assert!((context.factor("unseen") - 0.75).abs() < 1e-9);
    }

    #[test]
    fn bundled_sparse_contexts_do_not_invent_negative_evidence() {
        for words in [["on", "monday"], ["עם", "זאת"]] {
            let mut context = Context::default();
            for word in words {
                context.observe(word.into());
            }
            assert_eq!(context.suffixes.len(), 2);
            for word in ["morning", "unknown", "היום", "אלמוני"] {
                assert_eq!(context.factor(word), 1.0, "{words:?}: {word}");
            }
        }
    }

    #[test]
    fn excessive_successor_vocabulary_abstains_without_truncation() {
        let mut rows = vec![
            "a\t10000\t40000".to_owned(),
            "a b\t10000\t10000".to_owned(),
            "a b word0000\t2\t10000".to_owned(),
            "b\t10000\t40000".to_owned(),
        ];
        for index in 0..=MAX_SUCCESSORS {
            rows.push(format!("b word{index:04}\t2\t10000"));
            rows.push(format!("word{index:04}\t2\t40000"));
        }
        rows.sort_unstable();
        let model = Box::leak(rows.join("\n").into_boxed_str());
        let mut context = Context::with_model(model);
        for word in ["a", "b"] {
            context.observe(word.into());
        }
        assert!(context.likelihoods.is_empty());
        for word in ["word0000", "word4096", "unknown"] {
            assert_eq!(context.factor(word), 1.0, "{word}");
        }
    }

    #[test]
    fn sparse_predictions_match_dense_interpolation_in_both_languages() {
        let mut raw = include_str!("intent_counts.tsv");
        while raw.starts_with('#') {
            raw = raw.split_once('\n').unwrap().1;
        }
        let mut checked = 0;
        for key in Model::bundled()
            .0
            .lines()
            .filter_map(|row| row.split_once('\t')?.0.rsplit_once(' ').map(|p| p.0))
            .filter(|prefix| prefix.contains(' '))
            .step_by(97)
        {
            let mut sparse = Context::default();
            let mut dense = Context::with_model(raw);
            for word in key.split(' ') {
                sparse.observe(word.into());
                dense.observe(word.into());
            }
            for word in dense
                .likelihoods
                .keys()
                .copied()
                .chain(["unknown", "אלמוני"])
            {
                assert!(
                    (sparse.factor(word) - dense.factor(word)).abs() < 1e-10,
                    "{key} {word}"
                );
                checked += 1;
            }
        }
        assert!(checked > 1000);
    }

    #[test]
    fn bundled_model_is_sorted_searchable_and_keeps_true_denominators() {
        let model = Model::bundled();
        let mut source = include_str!("intent_counts.tsv")
            .lines()
            .filter(|line| !line.starts_with('#'));
        let mut previous = "";
        let mut orders = [0; ORDER];
        for row in model.0.lines() {
            let mut fields = row.split('\t');
            let key = fields.next().unwrap();
            assert!(previous < key, "unsorted or duplicate key {key:?}");
            previous = key;
            let count: u32 = fields.next().unwrap().parse().unwrap();
            let total: u32 = fields.next().unwrap().parse().unwrap();
            assert!(count >= 2 && count <= total);
            let order = key.split(' ').count();
            assert!((1..=ORDER).contains(&order));
            orders[order - 1] += 1;
            assert_eq!(model.row(key), Some((count, total)));
            let original = source.next().unwrap();
            assert_eq!(original, format!("{key}\t{count}\t{total}"));
            if let Some((prefix, word)) = key.rsplit_once(' ') {
                assert_eq!(model.row(prefix).unwrap().0, total);
                assert_eq!(
                    fields.next().unwrap().parse::<u32>().unwrap(),
                    model.row(word).unwrap().0
                );
                if let Some((_, last)) = prefix.rsplit_once(' ') {
                    let bigram = format!("{last} {word}");
                    assert_eq!(
                        fields.next().unwrap().parse::<u32>().unwrap(),
                        model.row(&bigram).map_or(0, |r| r.0)
                    );
                }
            } else if let Some((mass, size)) = model.retained(key) {
                let counts: Vec<_> = model
                    .successors(key)
                    .map(|entry| u64::from(entry.1))
                    .collect();
                assert_eq!((mass, size), (counts.iter().sum(), counts.len()));
            }
        }
        assert_eq!(source.next(), None);
        assert!(orders.iter().all(|count| *count > 100));
        assert_eq!(model.row("not a measured corpus phrase"), None);
    }

    #[test]
    fn rejection_compares_original_and_every_runner_up() {
        assert_eq!(select(&[0.0, -5.0, -1.0], 4.0), Some(1));
        assert_eq!(select(&[0.0, -3.0, 10.0], 4.0), None);
        assert_eq!(select(&[0.0, -5.0, -5.0], 4.0), None);
        assert_eq!(select(&[0.0, f32::NAN], 4.0), None);
    }
}
