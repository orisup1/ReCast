//! One cache-local Bloom filter block per probe. A miss proves absence.
//! A hit still needs an exact comparison against the sorted dictionary.

pub(crate) fn probe(word: &str, blocks: usize) -> (usize, u64) {
    let mut hash = 0x811c9dc5u32;
    for byte in word.bytes() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x01000193);
    }
    // Mix adjacent endings into different blocks, even for short words.
    hash = (hash ^ (hash >> 16)).wrapping_mul(0x9e3779b1);
    let block = ((u64::from(hash) * blocks as u64) >> 32) as usize;
    let mask = (1u64 << (hash & 63)) | (1u64 << ((hash >> 6) & 63)) | (1u64 << ((hash >> 12) & 63));
    (block, mask)
}
