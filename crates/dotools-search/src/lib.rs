//! Two-tier launcher search. Build or rescan the index off the UI thread.
//! Begin a query synchronously, then spawn its owned extension future and pass
//! the resulting batch back to the same session. No search writes history.

mod files;
mod index;
mod matching;
mod session;

pub use files::{IndexConfig, ScanReport, VolumeKind};
pub use index::SearchIndex;
pub use matching::{app_bindings, binding_key};
pub use session::{SearchMerger, SearchSession};

pub const CRATE_NAME: &str = "dotools-search";

#[cfg(test)]
mod tests;
