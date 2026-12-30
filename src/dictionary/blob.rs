//! Allocation-free lookup over sorted dictionary and frequency blobs.

#[derive(Clone, Copy)]
pub struct Dict {
    pub(super) blob: &'static str,
    filter: &'static [[u8; 8]],
    index: PrefixIndex,
}

#[derive(Clone, Copy)]
pub struct Freq {
    words: &'static str,
    // Each record holds the exclusive UTF-8 end offset and the source rank.
    records: &'static [[u8; 8]],
    signatures: &'static [[u8; 12]],
    index: PrefixIndex,
}

/// Small build-time indexes narrow searches to at most three opening letters.
/// Characters outside the indexed alphabet fall back to a wider search.
/// Test dictionaries can use the original full search without an index.
#[derive(Clone, Copy)]
struct PrefixIndex {
    ranges: &'static [u8],
    first: char,
    letters: usize,
}

impl PrefixIndex {
    const NONE: Self = Self {
        ranges: &[],
        first: 'a',
        letters: 0,
    };

    fn range(self, text: &str, blob_len: usize) -> std::ops::Range<usize> {
        let letter_index = |letter: char| {
            (letter as u32)
                .checked_sub(self.first as u32)
                .map(|index| index as usize)
                .filter(|&index| index < self.letters)
        };
        let mut chars = text.chars();
        let Some(row) = chars.next().and_then(letter_index) else {
            return 0..blob_len;
        };
        let column = chars.next().and_then(letter_index).map_or(0, |i| i + 1);
        let pairs = self.letters * (self.letters + 1);
        let mut slot = row * (self.letters + 1) + column;
        if column != 0 {
            if let Some(third) = chars.next().and_then(letter_index) {
                slot = pairs + (row * self.letters + column - 1) * self.letters + third;
            }
        }
        let offset = slot * 8;
        let start = u32::from_le_bytes(self.ranges[offset..offset + 4].try_into().unwrap());
        let end = u32::from_le_bytes(self.ranges[offset + 4..offset + 8].try_into().unwrap());
        start as usize..end as usize
    }
}

impl Dict {
    pub const fn new(blob: &'static str) -> Self {
        Self {
            blob,
            filter: &[],
            index: PrefixIndex::NONE,
        }
    }

    pub fn contains(self, word: &str) -> bool {
        let word = super::quotes::canonical(word);
        let word = word.as_ref();
        if !may_contain(self.filter, word) {
            return false;
        }
        let range = self.index.range(word, self.blob.len());
        lookup(&self.blob.as_bytes()[range], word.as_bytes()).is_some()
    }

    /// Visit the contiguous sorted run without allocating or scanning unrelated words.
    pub fn for_each_with_prefix(self, prefix: &str, mut visit: impl FnMut(&'static str)) {
        let prefix = super::quotes::canonical(prefix);
        let prefix = prefix.as_ref();
        let range = self.index.range(prefix, self.blob.len());
        let blob = &self.blob[range];
        let start = lower_bound(blob.as_bytes(), prefix.as_bytes());
        for word in blob[start..].lines() {
            if !word.starts_with(prefix) {
                break;
            }
            visit(word);
        }
    }
}

impl Freq {
    fn end(self, i: usize) -> usize {
        u32::from_le_bytes(self.records[i][..4].try_into().unwrap()) as usize
    }

    fn word(self, i: usize) -> &'static str {
        let start = if i == 0 { 0 } else { self.end(i - 1) };
        &self.words[start..self.end(i)]
    }

    fn rank_at(self, i: usize) -> u32 {
        u32::from_le_bytes(self.records[i][4..].try_into().unwrap())
    }

    // Indexed runs through three letters start at the first matching word.
    // Longer prefixes and unindexed input still need a binary search.
    fn prefix_run(self, prefix: &str) -> std::ops::Range<usize> {
        let mut run = self.index.range(prefix, self.records.len());
        if !run.is_empty() && !self.word(run.start).starts_with(prefix) {
            let mut high = run.end;
            while run.start < high {
                let mid = run.start + (high - run.start) / 2;
                if self.word(mid) < prefix {
                    run.start = mid + 1;
                } else {
                    high = mid;
                }
            }
        }
        run
    }

    /// Visit the same sorted English runs for custom lists and higher rank
    /// limits. The built-in index can usually rule out a word before loading it.
    pub(crate) fn edited_openings(
        self,
        max_rank: u32,
        possible: impl Fn(u64) -> bool,
        mut visit: impl FnMut(&str, u32),
    ) {
        if max_rank <= super::signature::INDEX_RANK && !self.signatures.is_empty() {
            for entry in self.signatures {
                if possible(u64::from_le_bytes(entry[..8].try_into().unwrap())) {
                    let i = u32::from_le_bytes(entry[8..].try_into().unwrap()) as usize;
                    let rank = self.rank_at(i);
                    if rank <= max_rank {
                        visit(self.word(i), rank);
                    }
                }
            }
        } else {
            self.for_each_with_prefix("", |word, rank| {
                if rank <= max_rank {
                    visit(word, rank);
                }
            });
        }
    }

    pub fn rank(self, word: &str) -> Option<u32> {
        let word = super::quotes::canonical(word);
        let i = self.prefix_run(&word).next()?;
        (self.word(i) == word).then(|| self.rank_at(i))
    }

    pub fn for_each_with_prefix(self, prefix: &str, mut visit: impl FnMut(&'static str, u32)) {
        self.visit_prefix(prefix, |word, rank| {
            visit(word, rank);
            true
        });
    }

    /// A speculative scan may yield the worker to a finished word or gesture.
    pub(crate) fn visit_prefix(
        self,
        prefix: &str,
        mut visit: impl FnMut(&'static str, u32) -> bool,
    ) -> bool {
        let prefix = super::quotes::canonical(prefix);
        for i in self.prefix_run(&prefix) {
            let word = self.word(i);
            if !word.starts_with(prefix.as_ref()) {
                break;
            }
            if !visit(word, self.rank_at(i)) {
                return false;
            }
        }
        true
    }

    pub(crate) fn bundled_english(self) -> bool {
        // Only the built-in English list has a changed-opening index.
        !self.signatures.is_empty()
    }
}

#[cfg(test)]
impl Freq {
    pub(crate) const EMPTY: Self = Self {
        words: "",
        records: &[],
        signatures: &[],
        index: PrefixIndex::NONE,
    };

    pub(crate) fn of(entries: &[(&str, u32)]) -> Self {
        let mut entries = entries.to_vec();
        entries.sort_unstable();
        let mut words = String::new();
        let mut records = Vec::new();
        for (word, rank) in entries {
            words.push_str(word);
            let mut record = [0; 8];
            record[..4].copy_from_slice(&(words.len() as u32).to_le_bytes());
            record[4..].copy_from_slice(&rank.to_le_bytes());
            records.push(record);
        }
        Self {
            words: words.leak(),
            records: records.leak(),
            signatures: &[],
            index: PrefixIndex::NONE,
        }
    }
}

fn may_contain(filter: &[[u8; 8]], word: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let (block, mask) = super::filter::probe(word, filter.len());
    u64::from_le_bytes(filter[block]) & mask == mask
}

/// The filter rejects most misses without touching the phrase table.
/// The exact tab boundary distinguishes a full key from a shared prefix.
pub(super) fn spacing_row(word: &str) -> Option<(&'static str, &'static str)> {
    let data = recast_data::SPACING;
    let filter = recast_data::SPACING_FILTER.as_chunks::<8>().0;
    if word.len() < 4 || !may_contain(filter, word) {
        return None;
    }
    let start = lower_bound(data.as_bytes(), word.as_bytes());
    let row = data[start..].lines().next()?;
    let (key, fields) = row.split_once('\t')?;
    (key == word).then(|| fields.split_once('\t'))?
}

fn lookup<'a>(blob: &'a [u8], needle: &[u8]) -> Option<&'a [u8]> {
    let (mut low, mut high) = (0usize, blob.len());
    while low < high {
        let middle = low + (high - low) / 2;
        let start = match blob[low..middle].iter().rposition(|&byte| byte == b'\n') {
            Some(index) => low + index + 1,
            None => low,
        };
        let end = start
            + blob[start..]
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(blob.len() - start);
        let line = &blob[start..end];
        match line.cmp(needle) {
            std::cmp::Ordering::Less => low = end + 1,
            std::cmp::Ordering::Greater => high = start,
            std::cmp::Ordering::Equal => return Some(line),
        }
    }
    None
}

fn lower_bound(blob: &[u8], needle: &[u8]) -> usize {
    let (mut low, mut high) = (0usize, blob.len());
    while low < high {
        let middle = low + (high - low) / 2;
        let start = match blob[low..middle].iter().rposition(|&byte| byte == b'\n') {
            Some(index) => low + index + 1,
            None => low,
        };
        let end = start
            + blob[start..]
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(blob.len() - start);
        if &blob[start..end] < needle {
            low = end + 1;
        } else {
            high = start;
        }
    }
    low.min(blob.len())
}

pub const fn en_dict() -> Dict {
    Dict {
        blob: recast_data::EN_DICT,
        filter: recast_data::EN_DICT_FILTER.as_chunks::<8>().0,
        index: PrefixIndex {
            ranges: recast_data::EN_DICT_PREFIX,
            first: 'a',
            letters: 26,
        },
    }
}

pub const fn he_dict() -> Dict {
    Dict {
        blob: recast_data::HE_DICT,
        filter: recast_data::HE_DICT_FILTER.as_chunks::<8>().0,
        index: PrefixIndex {
            ranges: recast_data::HE_DICT_PREFIX,
            first: 'א',
            letters: 27,
        },
    }
}

pub const fn en_freq() -> Freq {
    Freq {
        words: recast_data::EN_FREQ,
        signatures: recast_data::EN_FREQ_SIGNATURES.as_chunks::<12>().0,
        records: recast_data::EN_FREQ_RANKS.as_chunks::<8>().0,
        index: PrefixIndex {
            ranges: recast_data::EN_FREQ_PREFIX,
            first: 'a',
            letters: 26,
        },
    }
}

pub const fn he_freq() -> Freq {
    Freq {
        words: recast_data::HE_FREQ,
        signatures: &[],
        records: recast_data::HE_FREQ_RANKS.as_chunks::<8>().0,
        index: PrefixIndex {
            ranges: recast_data::HE_FREQ_PREFIX,
            first: 'א',
            letters: 27,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hebrew_keyboard_quotes_match_dictionary_and_frequency_quotes() {
        let dictionary = he_dict();
        let frequency = he_freq();
        let mut checked = 0;
        for word in dictionary
            .blob
            .lines()
            .filter(|word| word.contains(['\'', '"']))
        {
            let keyboard = word.replace('\'', "׳").replace('"', "״");
            assert!(dictionary.contains(&keyboard), "{keyboard}");
            assert_eq!(
                frequency.rank(word),
                frequency.rank(&keyboard),
                "{keyboard}"
            );
            checked += 1;
        }
        assert!(checked > 1_000, "quoted vocabulary shrank: {checked}");
        for prefix in ["ג'י", "צה\""] {
            let keyboard = prefix.replace('\'', "׳").replace('"', "״");
            let mut plain = Vec::new();
            let mut alternate = Vec::new();
            dictionary.for_each_with_prefix(prefix, |word| plain.push(word.to_owned()));
            dictionary.for_each_with_prefix(&keyboard, |word| alternate.push(word.to_owned()));
            assert!(!plain.is_empty(), "{prefix}");
            assert_eq!(plain, alternate);
        }
    }

    #[test]
    fn prefix_indexes_preserve_every_embedded_entry() {
        for dict in [en_dict(), he_dict()] {
            for word in dict.blob.lines() {
                assert!(
                    dict.contains(word),
                    "missing indexed dictionary entry: {word}"
                );
            }
            let plain = Dict::new(dict.blob);
            for word in ["", "a", "z", "א", "ת", "dont", "don't", "שלום", "~", "🙂"] {
                assert_eq!(dict.contains(word), plain.contains(word), "{word}");
            }
            for word in dict.blob.lines().step_by(997) {
                let absent = format!("{word}\0");
                assert!(!dict.contains(&absent), "{absent:?}");
            }
        }
    }

    #[test]
    fn frequency_records_match_every_source_rank_in_sorted_order() {
        use std::collections::BTreeMap;
        for (freq, source, fold) in [
            (en_freq(), include_str!("../../en_freq.txt"), true),
            (he_freq(), include_str!("../../he_freq.txt"), false),
        ] {
            let mut expected = BTreeMap::new();
            for (rank, word) in source
                .lines()
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .enumerate()
            {
                let mut word = super::super::quotes::canonical(word).into_owned();
                if fold {
                    word.make_ascii_lowercase();
                }
                let stripped = word.replace(['\'', '"'], "");
                if !stripped.is_empty() {
                    expected.entry(stripped).or_insert(rank as u32);
                }
                expected.entry(word).or_insert(rank as u32);
            }
            assert_eq!(freq.records.len(), expected.len());
            assert_eq!(freq.end(freq.records.len() - 1), freq.words.len());
            for (i, (word, rank)) in expected.into_iter().enumerate() {
                assert_eq!(freq.word(i), word);
                assert_eq!(freq.rank_at(i), rank);
                assert_eq!(freq.rank(&word), Some(rank), "{word}");
            }
        }
    }

    #[test]
    fn spelling_index_matches_source_order_and_counts() {
        let freq = en_freq();
        let mut entries = freq.signatures.iter();
        for i in 0..freq.records.len() {
            if freq.rank_at(i) <= super::super::signature::INDEX_RANK {
                let record = entries.next().unwrap();
                assert_eq!(
                    u32::from_le_bytes(record[8..].try_into().unwrap()) as usize,
                    i
                );
                assert_eq!(
                    u64::from_le_bytes(record[..8].try_into().unwrap()),
                    super::super::signature::letters(freq.word(i).as_bytes())
                );
            }
        }
        assert!(entries.next().is_none());
        for limit in [0, 1, 10_000, 15_000, 15_001, u32::MAX] {
            let mut actual = Vec::new();
            freq.edited_openings(
                limit,
                |_| true,
                |word, rank| actual.push((word.to_owned(), rank)),
            );
            let expected: Vec<_> = (0..freq.records.len())
                .filter(|&i| freq.rank_at(i) <= limit)
                .map(|i| (freq.word(i).to_owned(), freq.rank_at(i)))
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn indexed_prefix_scans_match_full_blob_searches() {
        for dict in [en_dict(), he_dict()] {
            let plain = Dict::new(dict.blob);
            let collect = |dict: Dict, prefix: &str| {
                let mut found = Vec::new();
                dict.for_each_with_prefix(prefix, |word| found.push(word));
                found
            };
            for prefix in ["", "a", "z", "א", "ת", "don't", "שלו", "~", "🙂"] {
                assert_eq!(collect(dict, prefix), collect(plain, prefix), "{prefix}");
            }
            let start = dict.index.first as u32;
            for first in start..start + dict.index.letters as u32 {
                let first = char::from_u32(first).unwrap();
                let prefix = first.to_string();
                assert_eq!(collect(dict, &prefix), collect(plain, &prefix), "{prefix}");
                for second in start..start + dict.index.letters as u32 {
                    let second = char::from_u32(second).unwrap();
                    let prefix = format!("{first}{second}");
                    assert_eq!(collect(dict, &prefix), collect(plain, &prefix), "{prefix}");
                }
            }
        }
        for freq in [en_freq(), he_freq()] {
            let plain = Freq {
                index: PrefixIndex::NONE,
                ..freq
            };
            let collect = |freq: Freq, prefix: &str| {
                let mut found = Vec::new();
                freq.for_each_with_prefix(prefix, |word, rank| {
                    found.push((word, rank));
                });
                found
            };
            for prefix in ["", "a", "z", "א", "ת", "don't", "שלו", "~", "🙂"] {
                assert_eq!(collect(freq, prefix), collect(plain, prefix), "{prefix}");
            }
            let start = freq.index.first as u32;
            for first in start..start + freq.index.letters as u32 {
                let first = char::from_u32(first).unwrap();
                let prefix = first.to_string();
                assert_eq!(collect(freq, &prefix), collect(plain, &prefix), "{prefix}");
                for second in start..start + freq.index.letters as u32 {
                    let second = char::from_u32(second).unwrap();
                    let mut prefix = format!("{first}{second}");
                    assert_eq!(collect(freq, &prefix), collect(plain, &prefix), "{prefix}");
                    for third in start..start + freq.index.letters as u32 {
                        prefix.push(char::from_u32(third).unwrap());
                        assert_eq!(collect(freq, &prefix), collect(plain, &prefix), "{prefix}");
                        prefix.pop();
                    }
                }
            }
        }
    }
}
