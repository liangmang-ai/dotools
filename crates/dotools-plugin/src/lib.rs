//! Host-side plugin lifecycle and bounded, declarative execution.
//!
//! Run synchronous store calls on a blocking thread. Supply authenticated client
//! identities from the host, never from a manifest or an IPC parameter. Records,
//! traces and previews are internal data: apply client privacy grants before IPC.
mod actions;
mod catalog;
mod manager;
mod policy;
pub mod quickjs_worker;
mod workflow;

pub use actions::{ActionSink, MockActionSink, PlatformActionSink, RunningAppControl};
pub use catalog::AppCatalog;
pub use manager::{ApprovalPreview, MutationContext, PluginManager, ShortcutChange};
pub use policy::TriggerBindings;
pub use workflow::{ExecutionReport, StepResult, StepTrace, WorkflowExecutor};

pub const CRATE_NAME: &str = "dotools-plugin";

#[cfg(test)]
mod tests;
