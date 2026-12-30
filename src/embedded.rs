//! Build the generated data once for both the executable and its test harness.

pub static EN_DICT: &str = include_str!(concat!(env!("OUT_DIR"), "/en_dict.blob"));
pub static EN_DICT_FILTER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/en_dict.filter"));
pub static EN_DICT_PREFIX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/en_dict.prefix"));
pub static HE_DICT: &str = include_str!(concat!(env!("OUT_DIR"), "/he_dict.blob"));
pub static HE_DICT_FILTER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/he_dict.filter"));
pub static HE_DICT_PREFIX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/he_dict.prefix"));
pub static EN_FREQ: &str = include_str!(concat!(env!("OUT_DIR"), "/en_freq.blob"));
pub static EN_FREQ_SIGNATURES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/en_freq.signatures"));
pub static EN_FREQ_RANKS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/en_freq.ranks"));
pub static EN_FREQ_PREFIX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/en_freq.prefix"));
pub static HE_FREQ: &str = include_str!(concat!(env!("OUT_DIR"), "/he_freq.blob"));
pub static HE_FREQ_RANKS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/he_freq.ranks"));
pub static HE_FREQ_PREFIX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/he_freq.prefix"));
pub static INTENT: &str = include_str!(concat!(env!("OUT_DIR"), "/intent.blob"));
pub static OFFER_PHRASES: &str = include_str!(concat!(env!("OUT_DIR"), "/offer_phrases.blob"));
pub static SPACING: &str = include_str!(concat!(env!("OUT_DIR"), "/spacing.blob"));
pub static SPACING_FILTER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spacing.filter"));
pub static EN_TECH: &str = include_str!(concat!(env!("OUT_DIR"), "/en_tech.blob"));
