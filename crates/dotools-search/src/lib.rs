//! Two-tier search engine:
//! - Tier 1: Bounded in-memory index with Chinese full-pinyin & initials matching (nucleo-matcher + pinyin)
//! - Tier 2: Async OS file search fusion (Spotlight / Windows Search / optional Everything)
//! - QueryId stale-result discarding & anti-jump selection stability
//! - Frecency scoring & recent history/pinned integration

pub const CRATE_NAME: &str = "dotools-search";
