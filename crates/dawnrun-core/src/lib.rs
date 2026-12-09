//! Dawnrun core: queue folder layout, prompt metadata and the queue manifest.

pub mod agents;
pub mod attachments;
pub mod capabilities;
pub mod defaults;
#[cfg(target_os = "linux")]
pub mod dictation;
pub mod docx;
pub mod error;
pub mod i18n;
pub mod keep_awake;
pub mod manifest;
pub mod orchestrator;
pub mod paths;
pub mod prompt_meta;
pub mod queue;
pub mod report;
pub mod snapshot;
pub mod team;
pub mod team_suggest;
pub mod translate;

pub use error::Error;
