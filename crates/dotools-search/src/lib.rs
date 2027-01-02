//! In-memory launcher search. Build or rescan the index off the UI thread.
//! Searching does not write history.

mod files;
mod index;
mod matching;

pub use files::{IndexConfig, ScanReport, VolumeKind};
pub use index::SearchIndex;
pub use matching::{AppBindings, app_bindings, binding_key};

pub const CRATE_NAME: &str = "dotools-search";

#[cfg(test)]
mod tests;
