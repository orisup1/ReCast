// Build script: dictionary preprocessing (every target) + Windows resource
// embedding (Windows target only).
//
// ── Dictionary preprocessing ─────────────────────────────────────────────────
// The word lists ship as plain one-word-per-line text, but the binary embeds a
// *prepared* form of them: ASCII-folded, punctuation-stripped variants added,
// deduplicated and sorted. Doing that here instead of at startup is what lets
// `dictionary.rs` binary-search the embedded blob directly — the program never
// builds a `HashSet`, so ~100 MB of hash-table heap becomes zero, and the
// several hundred milliseconds of startup parsing become nothing at all.
//
// Sorted output in OUT_DIR, read directly from executable data:
//   *_dict.blob   one word per line
//   *_freq.blob   concatenated UTF-8 words
//   *_freq.ranks  little-endian u32 pairs (exclusive byte end, source rank)
//   *.prefix      little-endian u32 ranges for up to three opening letters,
//                 in dictionary bytes or frequency records respectively
//
// ── Windows resources ───────────────────────────────────────────────────────
// Turns the Windows binary into a "full app": the executable carries the ReCast
// icon (shown in Explorer, the taskbar, Alt-Tab and the file's Properties) and a
// VERSIONINFO block (product name, version, copyright). This is the Windows
// analogue of the macOS .app bundle's Info.plist + AppIcon.icns — Windows has no
// bundle format, so the identity lives inside the .exe itself.
//
// Only runs when the *target* is Windows, so Linux/macOS builds are unaffected.
// On a native MSVC build winresource uses rc.exe automatically; when
// cross-compiling with the GNU (mingw-w64) toolchain we point it at the
// prefixed windres/ar.

#[path = "src/dictionary/filter.rs"]
mod filter;
#[path = "src/dictionary/quotes.rs"]
mod quotes;
#[path = "src/dictionary/signature.rs"]
mod signature;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/dictionary/quotes.rs");
    println!("cargo:rerun-if-changed=src/dictionary/filter.rs");
    println!("cargo:rerun-if-changed=src/dictionary/signature.rs");
    prepare_dictionaries();
    prepare_intent();
    embed_windows_resources();
}

/// Both word lists and both frequency lists, sorted and folded into the blobs
/// `dictionary.rs` embeds.
fn prepare_dictionaries() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));

    // `ascii_fold` mirrors what the runtime used to do while parsing: English
    // entries are lowercased, and an apostrophe/quote-stripped variant is added
    // so a typed `dont` matches the entry `don't` (the English keymap can't
    // produce `'`). Hebrew has no case, but its lists do contain `"` in
    // abbreviations, so the stripped variant is added there too.
    for (src, dst) in [
        ("en_dict.txt", "en_dict.blob"),
        ("he_dict.txt", "he_dict.blob"),
        ("en_tech.txt", "en_tech.blob"),
    ] {
        println!("cargo:rerun-if-changed={src}");
        let mut content = read(src);
        if src == "en_dict.txt" {
            content.push('\n');
            content.push_str(&read("en_tech.txt"));
        }
        // Normalize the buffer once and sort borrowed slices. Only words
        // with a second, quote-free spelling need a separate allocation.
        content.make_ascii_lowercase();
        let content = quotes::canonical(&content);
        let mut words: Vec<_> = content
            .lines()
            .map(str::trim)
            .filter(|word| !word.is_empty())
            .collect();
        let variants: Vec<_> = words.iter().filter_map(|word| strip_quotes(word)).collect();
        words.extend(variants.iter().map(String::as_str));
        words.sort_unstable();
        words.dedup();
        let path = out_dir.join(dst);
        let blob = words.join("\n");
        write(&path, &blob);
        if src != "en_tech.txt" {
            // Eight bits per word. Only the two large dictionaries use this.
            write_filter(&path, words.iter().copied());
            let mut offset = 0;
            write_prefix_index(
                &path,
                src,
                blob.split_inclusive('\n').map(|line| {
                    let start = offset;
                    offset += line.len();
                    (line, start, offset)
                }),
            );
        }
    }

    // Preserve the source rank through sorting. A fixed-size record lets
    // spelling scans step directly to the next word and read its rank.
    for (src, dst, fold) in [
        ("en_freq.txt", "en_freq.blob", true),
        ("he_freq.txt", "he_freq.blob", false),
    ] {
        println!("cargo:rerun-if-changed={src}");
        let content = read(src);
        // First rank wins for a repeated word (its best/most-common position),
        // matching the old `entry().or_insert(rank)`.
        let mut best: HashMap<String, u32> = HashMap::with_capacity(content.len() / 8);
        let mut rank: u32 = 0;
        for line in content.lines() {
            let word = line.trim();
            if word.is_empty() {
                continue;
            }
            let canonical = quotes::canonical(word);
            let word = if fold {
                canonical.to_ascii_lowercase()
            } else {
                canonical.into_owned()
            };
            if let Some(stripped) = strip_quotes(&word) {
                best.entry(stripped).or_insert(rank);
            }
            best.entry(word).or_insert(rank);
            rank += 1;
        }
        let mut entries: Vec<(String, u32)> = best.into_iter().collect();
        entries.sort_unstable();
        let path = out_dir.join(dst);
        if fold {
            // Preserve traversal order so equal scores and runners-up are stable.
            let mut signatures = Vec::new();
            for (i, (word, rank)) in entries.iter().enumerate() {
                if *rank <= signature::INDEX_RANK {
                    signatures
                        .extend_from_slice(&signature::letters(word.as_bytes()).to_le_bytes());
                    signatures.extend_from_slice(&u32::try_from(i).unwrap().to_le_bytes());
                }
            }
            std::fs::write(path.with_extension("signatures"), signatures)
                .expect("write spelling index");
        }
        let mut words = String::with_capacity(content.len());
        let mut records = Vec::with_capacity(entries.len() * 8);
        for (word, rank) in &entries {
            words.push_str(word);
            let end = u32::try_from(words.len()).expect("frequency words exceed 4 GiB");
            records.extend_from_slice(&end.to_le_bytes());
            records.extend_from_slice(&rank.to_le_bytes());
        }
        write(&path, &words);
        std::fs::write(path.with_extension("ranks"), records)
            .unwrap_or_else(|e| panic!("writing ranks for {src}: {e}"));
        write_prefix_index(
            &path,
            src,
            entries
                .iter()
                .enumerate()
                .map(|(i, (word, _))| (word.as_str(), i, i + 1)),
        );
    }
}

fn write_filter<'a>(path: &Path, words: impl ExactSizeIterator<Item = &'a str>) {
    let mut blocks = vec![0u64; words.len().div_ceil(8)];
    for word in words {
        let (index, mask) = filter::probe(word, blocks.len());
        blocks[index] |= mask;
    }
    let bytes: Vec<_> = blocks.into_iter().flat_map(u64::to_le_bytes).collect();
    std::fs::write(path.with_extension("filter"), bytes).expect("write dictionary filter");
}

/// Prepare the measured context model and derive explicit-offer priors.
fn prepare_intent() {
    println!("cargo:rerun-if-changed=src/intent_counts.tsv");
    // Lexical trust matches build_phrases.py before technical additions or folding.
    let mut allowed = HashSet::new();
    for language in ["en", "he"] {
        let frequency = read(&format!("{language}_freq.txt")).to_lowercase();
        // Index only the frequency shortlist, then intersect it with the
        // raw dictionary without building a hash table for every word.
        let mut candidates: HashSet<_> = frequency
            .lines()
            .take(20_000)
            .filter(|word| (2..=20).contains(&word.chars().count()))
            .collect();
        let dictionary = read(&format!("{language}_dict.txt")).to_lowercase();
        allowed.extend(
            dictionary
                .lines()
                .filter_map(|word| candidates.take(word))
                .map(str::to_owned),
        );
    }
    let data = read("src/intent_counts.tsv");
    let counts: HashMap<_, _> = data
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), 3, "invalid intent count row");
            (
                fields[0],
                (
                    fields[1].parse::<u32>().expect("intent count"),
                    fields[2].parse::<u32>().expect("intent denominator"),
                ),
            )
        })
        .collect();
    // Higher-order predictions only change the relative weight of their own
    // successors. Embed the one-word baseline mass and matching bigram count
    // so a common word never requires materializing its entire vocabulary.
    let mut retained = HashMap::<&str, (u64, usize)>::new();
    for (&key, &(count, _)) in &counts {
        if let Some((previous, next)) = key.split_once(' ') {
            if !next.contains(' ') {
                let entry = retained.entry(previous).or_default();
                entry.0 += u64::from(count);
                entry.1 += 1;
            }
        }
    }
    let mut model = String::with_capacity(data.len());
    for row in data.lines().filter(|line| !line.starts_with('#')) {
        model.push_str(row);
        let (key, _) = row.split_once('\t').expect("intent count row");
        if let Some((context, word)) = key.rsplit_once(' ') {
            model.push('\t');
            model.push_str(&counts[word].0.to_string());
            if let Some((_, last)) = context.rsplit_once(' ') {
                let bigram = &key[context.len() - last.len()..];
                model.push('\t');
                model.push_str(&counts.get(bigram).map_or(0, |entry| entry.0).to_string());
            }
        } else if let Some((mass, size)) = retained.get(key) {
            assert!(*mass <= u64::from(counts[key].0));
            model.push_str(&format!("\t{mass}\t{size}"));
        }
        model.push('\n');
    }
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    write(&out_dir.join("intent.blob"), &model);
    prepare_spacing(&out_dir, &counts, &allowed);

    let mut phrases = Vec::new();
    for (&key, &(count, previous_count)) in &counts {
        let Some((previous, next)) = key.split_once(' ') else {
            continue;
        };
        if count < 5
            || u64::from(count) * 20 < u64::from(previous_count)
            || !allowed.contains(previous)
            || !allowed.contains(next)
        {
            continue;
        }
        let Some(&(_, total)) = counts.get(previous) else {
            continue;
        };
        let Some(&(next_count, _)) = counts.get(next) else {
            continue;
        };
        let association = f64::from(count) * f64::from(total)
            / (f64::from(previous_count) * f64::from(next_count));
        if association >= 3.0 {
            let weight = (1.0 + association.log2()).min(4.0);
            phrases.push(format!("{key}\t{weight}"));
        }
    }
    phrases.sort_unstable();
    write(&out_dir.join("offer_phrases.blob"), &phrases.join("\n"));
}

/// Match the entire unspaced token with one lookup. Never try arbitrary
/// partitions at typing time. Even a rare competing segmentation vetoes a
/// measured phrase (e.g. "be at the" versus "beat the").
fn prepare_spacing(out: &Path, counts: &HashMap<&str, (u32, u32)>, allowed: &HashSet<String>) {
    println!("cargo:rerun-if-changed=src/phrases.tsv");
    println!("cargo:rerun-if-changed=src/dictionary/spacing.txt");
    let mut readings = HashMap::new();
    for (&phrase, &(count, _)) in counts {
        if phrase.contains(' ') {
            readings
                .entry(phrase.replace(' ', ""))
                .and_modify(|entry| *entry = None)
                .or_insert(Some((phrase, count)));
        }
    }

    // Two spellings that differ by one insertion, deletion, substitution or
    // adjacent swap share a signature. Some more distant pairs also collide.
    // In either case leave the measured split to explicit suggestions.
    let signatures: HashSet<_> = allowed
        .iter()
        .flat_map(|word| spelling_signatures(word))
        .collect();
    let mut entries = BTreeMap::new();
    for (joined, reading) in readings {
        let Some((phrase, count)) = reading else {
            continue;
        };
        let length = joined.chars().count();
        let words = phrase.split(' ').count();
        if count < 5
            || length < 6
            || counts.contains_key(joined.as_str())
            || !phrase
                .split(' ')
                .all(|part| allowed.contains(part) || (words >= 3 && part == "a"))
        {
            continue;
        }
        // Longer sequences require evidence for the entire phrase. Repeated
        // pairs alone cannot establish a three- or four-word reading.
        let automatic = count >= if words == 2 { 15 } else { 8 }
            && !spelling_signatures(&joined).any(|key| signatures.contains(&key));
        entries.insert(
            joined,
            (
                phrase.to_owned(),
                if automatic { "measured" } else { "manual" },
            ),
        );
    }
    for row in read("src/phrases.tsv")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
    {
        let mut parts = row.split('\t');
        let first = parts.next().expect("phrase start");
        let last = parts.next().expect("phrase end");
        entries.insert(
            format!("{first}{last}"),
            (format!("{first} {last}"), "curated"),
        );
    }
    for phrase in read("src/dictionary/spacing.txt")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
    {
        let joined = phrase.replace(' ', "");
        if let Some((previous, _)) = entries.insert(joined, (phrase.to_owned(), "reviewed")) {
            assert_eq!(previous, phrase, "conflicting spacing repairs");
        }
    }
    let path = out.join("spacing.blob");
    write_filter(&path, entries.keys().map(String::as_str));
    let mut data = String::new();
    for (word, (phrase, source)) in entries {
        data.push_str(&format!("{word}\t{phrase}\t{source}\n"));
    }
    write(&path, &data);
}

fn spelling_signatures(word: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(word.to_owned()).chain(word.char_indices().map(|(offset, ch)| {
        let mut key = word[..offset].to_owned();
        key.push_str(&word[offset + ch.len_utf8()..]);
        key
    }))
}

/// The apostrophe/quote-free variant of `word`, or `None` when there is nothing
/// to strip (or nothing left afterwards).
fn strip_quotes(word: &str) -> Option<String> {
    if !word.bytes().any(|b| b == b'\'' || b == b'"') {
        return None;
    }
    let stripped: String = word.chars().filter(|c| *c != '\'' && *c != '"').collect();
    (!stripped.is_empty()).then_some(stripped)
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {path}: {e}"))
}

fn write(path: &PathBuf, content: &str) {
    std::fs::write(path, content).unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
}

/// Index the supported alphabets without changing the sorted text or folding.
/// Each row contains the whole first-letter run, then its second-letter runs.
/// Both dictionary and frequency blobs include three-letter runs.
fn write_prefix_index<'a>(
    path: &std::path::Path,
    source: &str,
    entries: impl Iterator<Item = (&'a str, usize, usize)>,
) {
    let (first, letters) = if source.starts_with("en_") {
        ('a', 26usize)
    } else {
        ('א', 27usize)
    };
    let letter_index = |letter: char| {
        (letter as u32)
            .checked_sub(first as u32)
            .map(|index| index as usize)
            .filter(|&index| index < letters)
    };
    let pairs = letters * (letters + 1);
    let mut ranges = vec![(0u32, 0u32); pairs + letters.pow(3)];
    for (word, start, end) in entries {
        let mut chars = word.chars();
        if let Some(row) = chars.next().and_then(letter_index) {
            let start = u32::try_from(start).expect("prefix start exceeds u32");
            let end = u32::try_from(end).expect("prefix end exceeds u32");
            let mut extend = |slot: usize| {
                let range = &mut ranges[slot];
                if range.1 == 0 {
                    range.0 = start;
                }
                range.1 = end;
            };
            let base = row * (letters + 1);
            extend(base);
            if let Some(column) = chars.next().and_then(letter_index) {
                extend(base + column + 1);
                if let Some(third) = chars.next().and_then(letter_index) {
                    extend(pairs + (row * letters + column) * letters + third);
                }
            }
        }
    }
    let bytes: Vec<u8> = ranges
        .into_iter()
        .flat_map(|(start, end)| start.to_le_bytes().into_iter().chain(end.to_le_bytes()))
        .collect();
    std::fs::write(path.with_extension("prefix"), bytes)
        .unwrap_or_else(|e| panic!("writing prefix index for {}: {e}", path.display()));
}

fn embed_windows_resources() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    // Rebuild if the icon changes.
    println!("cargo:rerun-if-changed=assets/recast.ico");

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/recast.ico");
    res.set("ProductName", "ReCast");
    res.set(
        "FileDescription",
        "ReCast — automatic English/Hebrew keyboard-layout correction",
    );
    res.set("OriginalFilename", "ReCast.exe");
    res.set("LegalCopyright", "© 2026 ReCast");
    // FileVersion / ProductVersion default to CARGO_PKG_VERSION, filled in by
    // winresource from the environment.

    // Cross-compiling from a non-Windows host with the GNU toolchain: use the
    // mingw-w64 tools by their target-prefixed names.
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" && !cfg!(target_os = "windows") {
        res.set_windres_path("x86_64-w64-mingw32-windres");
        res.set_ar_path("x86_64-w64-mingw32-ar");
    }

    if let Err(e) = res.compile() {
        // Don't hard-fail the build if the resource compiler is unavailable —
        // the binary still works, it just lacks the embedded icon/metadata.
        println!("cargo:warning=failed to embed Windows resources: {e}");
    }
}
