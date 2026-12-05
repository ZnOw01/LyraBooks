//! Persistent SQLite download queue service, worker loop, and download orchestrator.

pub mod orchestrator;
pub mod queue;

pub use orchestrator::{
    DownloadOrchestrator, DownloadOutcome, DownloadRequest, DownloadStopReason, FinalizingHook,
    ProgressCallback, StopSignal,
};
pub use queue::{DownloadQueueService, QueueEvent};
