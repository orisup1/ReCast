//! Lossy letter counts for the changed-opening spelling scan. Each set bit
//! identifies one particular occurrence. Higher repeats can be ignored, so
//! counting unmatched bits only underestimates the number of edits required.
pub(crate) const INDEX_RANK: u32 = 15_000;

pub(crate) fn letters(word: &[u8]) -> u64 {
    let mut mask = 0;
    for &c in word {
        if c.is_ascii_lowercase() {
            let bit = 1u64 << (c - b'a');
            mask |= if mask & bit == 0 { bit } else { bit << 26 };
        }
    }
    mask
}
