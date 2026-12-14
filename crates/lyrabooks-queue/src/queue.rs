//! Persistent SQLite download queue service, worker loop, and graceful shutdown.

use crate::orchestrator::{
    DownloadOrchestrator, DownloadOutcome, DownloadRequest, FinalizingHook, ProgressCallback,
    StopSignal,
};
use lyrabooks_api::OreillyClient;
use lyrabooks_core::{
    AuditEventType, AuditLogger, CancelOutcome, CancelResult, DownloadFormat, DownloadJobRecord,
    DownloadJobRepository, ErrorCode, JobCompletionResult, JobFailureDetails, JobProgressUpdate,
    JobStatus, LyraBooksConfig, LyraBooksError, LyraBooksResult, NewDownloadJob, OutputGuard,
    WorkerLock, sanitize_for_logs,
};
use parking_lot::Mutex;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, broadcast, watch};

const BROADCAST_CAPACITY: usize = 256;
const WORKER_ERROR_LOG_COOLDOWN: Duration = Duration::from_secs(60);

/// Real-time lifecycle events emitted by [`DownloadQueueService`].
#[derive(Debug, Clone)]
pub enum QueueEvent {
    Enqueued(DownloadJobRecord),
    Progress(DownloadJobRecord),
    Completed(DownloadJobRecord),
    Failed(DownloadJobRecord),
    Cancelled(DownloadJobRecord),
    ShutdownInterrupted { job_id: String },
    QueueChanged,
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct ActiveJobState {
    job_id: String,
    stop: StopSignal,
}

struct QueueShared {
    config: LyraBooksConfig,
    repo: Arc<DownloadJobRepository>,
    orchestrator: DownloadOrchestrator,
    audit: Option<Arc<AuditLogger>>,
    worker_done: watch::Receiver<bool>,
    active_job: Mutex<Option<ActiveJobState>>,
    shutdown_flag: AtomicBool,
    wake_notify: Notify,
    updates_tx: broadcast::Sender<QueueEvent>,
    latest_tx: watch::Sender<Option<DownloadJobRecord>>,
    wake_callback: Mutex<Option<WakeCallback>>,
}

impl QueueShared {
    fn trigger_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        if let Some(ref active) = *self.active_job.lock() {
            active.stop.trigger_shutdown();
        }
        self.wake_notify.notify_waiters();
    }

    fn emit_event(&self, event: QueueEvent) {
        let latest_snapshot = match &event {
            QueueEvent::Enqueued(r)
            | QueueEvent::Progress(r)
            | QueueEvent::Completed(r)
            | QueueEvent::Failed(r)
            | QueueEvent::Cancelled(r) => Some(r.clone()),
            QueueEvent::ShutdownInterrupted { .. } | QueueEvent::QueueChanged => {
                self.repo.get_latest().ok().flatten()
            }
        };
        self.latest_tx.send_replace(latest_snapshot);
        let _ = self.updates_tx.send(event);
        let cb = self.wake_callback.lock().clone();
        if let Some(wake) = cb {
            wake();
        }
    }

    fn refresh_latest(&self) {
        let latest = self.repo.get_latest().ok().flatten();
        self.latest_tx.send_replace(latest);
        let cb = self.wake_callback.lock().clone();
        if let Some(wake) = cb {
            wake();
        }
    }
}

struct ServiceDropGuard {
    shared: Arc<QueueShared>,
}

impl Drop for ServiceDropGuard {
    fn drop(&mut self) {
        self.shared.trigger_shutdown();
    }
}

/// Persistent SQLite-backed download queue service with a single background worker.
///
/// Cloning `DownloadQueueService` returns another handle to the same underlying worker.
#[derive(Clone)]
pub struct DownloadQueueService {
    guard: Arc<ServiceDropGuard>,
}

impl std::fmt::Debug for DownloadQueueService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadQueueService")
            .field("db_path", &self.guard.shared.repo.db_path())
            .field(
                "shutting_down",
                &self.guard.shared.shutdown_flag.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl DownloadQueueService {
    /// Start the persistent queue service on the current Tokio runtime.
    ///
    /// Opens `DownloadJobRepository`, acquires the non-blocking `flock` singleton lock,
    /// calls `requeue_inflight()` to recover interrupted jobs from previous runs, and
    /// spawns the background worker task.
    pub fn start(
        config: LyraBooksConfig,
        client: Arc<OreillyClient>,
        output_guard: Arc<OutputGuard>,
        audit: Option<Arc<AuditLogger>>,
    ) -> LyraBooksResult<Self> {
        let handle = tokio::runtime::Handle::try_current().map_err(|e| {
            LyraBooksError::new(
                ErrorCode::DownloadWorkerError,
                format!("Tokio runtime is required to start DownloadQueueService: {e}"),
            )
        })?;
        Self::start_on(&handle, config, client, output_guard, audit)
    }

    /// Start the persistent queue service on an explicit Tokio runtime `handle`.
    pub fn start_on(
        handle: &tokio::runtime::Handle,
        config: LyraBooksConfig,
        client: Arc<OreillyClient>,
        output_guard: Arc<OutputGuard>,
        audit: Option<Arc<AuditLogger>>,
    ) -> LyraBooksResult<Self> {
        if config.queue.max_queued_jobs == 0 {
            return Err(LyraBooksError::bad_request(
                "max_queued_jobs must be greater than zero",
            ));
        }

        let worker_lock =
            WorkerLock::try_acquire(&worker_lock_path(&config.paths.download_queue_db))?;
        let repo = Arc::new(DownloadJobRepository::open(
            &config.paths.download_queue_db,
            config.queue.terminal_job_retention,
        )?);
        repo.requeue_inflight()?;

        let initial_latest = repo.get_latest()?;
        let (done, worker_done) = watch::channel(false);
        let (updates_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (latest_tx, _) = watch::channel(initial_latest);

        let orchestrator = DownloadOrchestrator::new(client, output_guard, config.clone());

        let shared = Arc::new(QueueShared {
            config,
            repo,
            orchestrator,
            audit,
            worker_done,
            active_job: Mutex::new(None),
            shutdown_flag: AtomicBool::new(false),
            wake_notify: Notify::new(),
            updates_tx,
            latest_tx,
            wake_callback: Mutex::new(None),
        });

        // The task owns the lock until it actually stops, even if a caller times out.
        let worker_shared = Arc::clone(&shared);
        handle.spawn(async move {
            run_worker_loop(worker_shared).await;
            drop(worker_lock);
            done.send_replace(true);
        });

        tracing::info!("Download queue service started");
        Ok(Self {
            guard: Arc::new(ServiceDropGuard { shared }),
        })
    }

    /// Access the underlying [`DownloadJobRepository`].
    #[must_use]
    pub fn repository(&self) -> &Arc<DownloadJobRepository> {
        &self.guard.shared.repo
    }

    /// Access the [`DownloadOrchestrator`].
    #[must_use]
    pub fn orchestrator(&self) -> &DownloadOrchestrator {
        &self.guard.shared.orchestrator
    }

    /// Validate and enqueue a new download job, persisting it to SQLite and waking the worker.
    pub fn enqueue_download(
        &self,
        book_id: &str,
        formats: Vec<DownloadFormat>,
        selected_chapters: Option<Vec<usize>>,
        output_dir: &Path,
        skip_images: bool,
    ) -> LyraBooksResult<DownloadJobRecord> {
        let shared = &self.guard.shared;
        if shared.shutdown_flag.load(Ordering::Acquire) {
            return Err(LyraBooksError::new(
                ErrorCode::DownloadWorkerError,
                "Download queue service is shutting down",
            ));
        }

        let normalized_chapters = selected_chapters.filter(|v| !v.is_empty());

        let (validated_book_id, validated_formats, validated_output_dir) =
            shared.orchestrator.validate_request(
                book_id,
                &formats,
                normalized_chapters.as_deref(),
                output_dir,
            )?;

        let job = NewDownloadJob::create(
            validated_book_id,
            validated_output_dir,
            validated_formats,
            normalized_chapters,
            skip_images,
        );

        let record = shared
            .repo
            .enqueue_job(&job, shared.config.queue.max_queued_jobs)?;

        if let Some(ref audit) = shared.audit {
            let _ = audit.log_download(
                AuditEventType::DownloadStarted,
                &record.book_id,
                &record.job_id,
                true,
                None,
            );
        }

        shared.wake_notify.notify_one();
        shared.emit_event(QueueEvent::Enqueued(record.clone()));
        Ok(record)
    }

    /// Request user cancellation for `job_id`.
    ///
    /// Sets `cancel_requested = 1` in SQLite and triggers the active in-memory user-cancel
    /// signal if `job_id` is currently executing.
    pub fn cancel_job(&self, job_id: &str) -> LyraBooksResult<CancelResult> {
        let shared = &self.guard.shared;
        let result = shared.repo.request_cancel(job_id)?;

        match result.outcome {
            CancelOutcome::CancelSignalled => {
                if let Some(ref active) = *shared.active_job.lock()
                    && active.job_id == job_id
                {
                    active.stop.trigger_user_cancel();
                }
                if let Some(ref job) = result.job {
                    shared.emit_event(QueueEvent::Progress(job.clone()));
                } else {
                    shared.refresh_latest();
                }
            }
            CancelOutcome::CancelledImmediately => {
                if let Some(ref job) = result.job {
                    if let Some(ref audit) = shared.audit {
                        let _ = audit.log_download(
                            AuditEventType::DownloadCancelled,
                            &job.book_id,
                            &job.job_id,
                            false,
                            None,
                        );
                    }
                    shared.emit_event(QueueEvent::Cancelled(job.clone()));
                } else {
                    shared.refresh_latest();
                }
            }
            CancelOutcome::NotFound | CancelOutcome::AlreadyTerminal | CancelOutcome::TooLate => {}
        }

        Ok(result)
    }

    /// Cancel the latest active or queued job.
    pub fn cancel_latest(&self) -> LyraBooksResult<CancelResult> {
        let Some(job_id) = self.guard.shared.repo.get_latest_cancellable()? else {
            return Ok(CancelResult {
                outcome: CancelOutcome::NotFound,
                job: None,
            });
        };
        self.cancel_job(&job_id)
    }

    /// Fetch a job snapshot by ID.
    pub fn get_job(&self, job_id: &str) -> LyraBooksResult<Option<DownloadJobRecord>> {
        self.guard.shared.repo.get_job(job_id)
    }

    /// Fetch the most recently created job snapshot.
    pub fn get_latest(&self) -> LyraBooksResult<Option<DownloadJobRecord>> {
        self.guard.shared.repo.get_latest()
    }

    /// Fetch up to `limit` most recent jobs ordered newest first.
    pub fn list_recent(&self, limit: usize) -> LyraBooksResult<Vec<DownloadJobRecord>> {
        self.guard.shared.repo.list_recent(limit)
    }

    /// Subscribe to real-time [`QueueEvent`] updates.
    #[must_use]
    pub fn subscribe_updates(&self) -> broadcast::Receiver<QueueEvent> {
        self.guard.shared.updates_tx.subscribe()
    }

    /// Subscribe to a [`watch::Receiver`] tracking the latest job snapshot.
    #[must_use]
    pub fn subscribe_latest(&self) -> watch::Receiver<Option<DownloadJobRecord>> {
        self.guard.shared.latest_tx.subscribe()
    }

    /// Register an optional wake callback (e.g. Rune `AppHandle::update` trigger) invoked
    /// whenever queue state or progress changes.
    pub fn set_wake_callback(&self, cb: Option<WakeCallback>) {
        *self.guard.shared.wake_callback.lock() = cb;
    }

    /// Gracefully shut down the queue worker within `timeout` without marking in-flight
    /// jobs as cancelled (`cancel_requested` stays `0` so `requeue_inflight` resumes them).
    pub async fn shutdown(&self, timeout: Duration) -> bool {
        let shared = &self.guard.shared;
        shared.trigger_shutdown();

        let mut done = shared.worker_done.clone();
        match tokio::time::timeout(timeout, done.wait_for(|finished| *finished)).await {
            Ok(Ok(_)) => true,
            Ok(Err(_)) => {
                tracing::error!("Queue worker exited unexpectedly");
                false
            }
            Err(_) => {
                tracing::warn!("Download queue worker did not exit before shutdown timeout");
                false
            }
        }
    }
}

async fn run_worker_loop(shared: Arc<QueueShared>) {
    let poll_interval =
        Duration::from_secs_f64(shared.config.queue.poll_interval_seconds.max(0.05));
    let mut last_worker_err: Option<(String, Instant)> = None;

    while !shared.shutdown_flag.load(Ordering::Acquire) {
        let claimed = match shared.repo.claim_next_queued() {
            Ok(job) => job,
            Err(err) => {
                handle_worker_loop_error(&shared, &err, &mut last_worker_err);
                wait_for_wake_or_timeout(&shared, poll_interval).await;
                continue;
            }
        };

        let Some(job) = claimed else {
            wait_for_wake_or_timeout(&shared, poll_interval).await;
            continue;
        };

        if let Some(rec) = shared.repo.get_job(&job.job_id).ok().flatten() {
            shared.emit_event(QueueEvent::Progress(rec));
        }

        execute_claimed_job(&shared, job).await;
    }
}

async fn wait_for_wake_or_timeout(shared: &QueueShared, poll_interval: Duration) {
    let notified = shared.wake_notify.notified();
    if shared.shutdown_flag.load(Ordering::Acquire) {
        return;
    }
    let _ = tokio::time::timeout(poll_interval, notified).await;
}

async fn execute_claimed_job(shared: &Arc<QueueShared>, job: NewDownloadJob) {
    let stop = StopSignal::new();
    {
        let mut active = shared.active_job.lock();
        *active = Some(ActiveJobState {
            job_id: job.job_id.clone(),
            stop: stop.clone(),
        });
    }

    if shared.shutdown_flag.load(Ordering::Acquire) {
        stop.trigger_shutdown();
    }
    if shared
        .repo
        .is_cancel_requested(&job.job_id)
        .unwrap_or(false)
    {
        stop.trigger_user_cancel();
    }

    let last_persisted: Arc<Mutex<Option<(JobStatus, u8, usize)>>> = Arc::new(Mutex::new(None));
    let progress_shared = Arc::clone(shared);
    let progress_job_id = job.job_id.clone();
    let progress_stop = stop.clone();
    let progress_cache = Arc::clone(&last_persisted);

    let on_progress: ProgressCallback = Arc::new(move |update: JobProgressUpdate| {
        if progress_shared
            .repo
            .is_cancel_requested(&progress_job_id)
            .unwrap_or(false)
        {
            progress_stop.trigger_user_cancel();
            return;
        }
        if progress_stop.is_stopped() {
            return;
        }

        {
            let mut guard = progress_cache.lock();
            let key = (update.status, update.percentage, update.current_chapter);
            if *guard == Some(key) {
                return;
            }
            *guard = Some(key);
        }

        if let Ok(true) = progress_shared
            .repo
            .update_progress(&progress_job_id, &update)
            && let Ok(Some(rec)) = progress_shared.repo.get_job(&progress_job_id)
        {
            progress_shared.emit_event(QueueEvent::Progress(rec));
        }
    });

    let fin_shared = Arc::clone(shared);
    let fin_job_id = job.job_id.clone();
    let on_finalizing: FinalizingHook =
        Arc::new(move || fin_shared.repo.mark_finalizing(&fin_job_id));

    let req = DownloadRequest::from(&job);
    let result = shared
        .orchestrator
        .download(&req, &stop, Some(on_progress), Some(on_finalizing))
        .await;

    {
        let mut active = shared.active_job.lock();
        if active.as_ref().is_some_and(|a| a.job_id == job.job_id) {
            *active = None;
        }
    }

    match result {
        Ok(outcome) => handle_job_success(shared, &job, outcome),
        Err(err) => handle_job_failure(shared, &job, &stop, err),
    }
}

fn persisted(result: LyraBooksResult<bool>, job: &NewDownloadJob) -> bool {
    match result {
        Ok(changed) => changed,
        Err(err) => {
            tracing::error!(job_id = %job.job_id, error = %err, "Cannot persist terminal job status");
            false
        }
    }
}

fn handle_job_success(shared: &QueueShared, job: &NewDownloadJob, outcome: DownloadOutcome) {
    // Only a user cancel may void a finished download before completion is persisted.
    if shared
        .repo
        .is_cancel_requested(&job.job_id)
        .unwrap_or(false)
    {
        if !persisted(
            shared
                .repo
                .mark_cancelled(&job.job_id, Some("Download cancelled by user")),
            job,
        ) {
            return;
        }
        if let Some(ref audit) = shared.audit {
            let _ = audit.log_download(
                AuditEventType::DownloadCancelled,
                &job.book_id,
                &job.job_id,
                false,
                None,
            );
        }
        if let Ok(Some(rec)) = shared.repo.get_job(&job.job_id) {
            shared.emit_event(QueueEvent::Cancelled(rec));
        }
        return;
    }

    let completion = JobCompletionResult {
        title: outcome.title,
        epub: outcome.epub_path,
        pdf: outcome.pdf_paths,
    };

    match shared.repo.mark_completed(&job.job_id, &completion) {
        Ok(true) => {
            if let Some(ref audit) = shared.audit {
                let _ = audit.log_download(
                    AuditEventType::DownloadCompleted,
                    &job.book_id,
                    &job.job_id,
                    true,
                    None,
                );
            }
            if let Ok(Some(rec)) = shared.repo.get_job(&job.job_id) {
                shared.emit_event(QueueEvent::Completed(rec));
            }
        }
        Ok(false) => {
            if let Ok(Some(rec)) = shared.repo.get_job(&job.job_id)
                && rec.status.is_terminal()
            {
                shared.emit_event(QueueEvent::QueueChanged);
                return;
            }
            let err = LyraBooksError::new(
                ErrorCode::DownloadWorkerError,
                "Download job could not transition to completed",
            );
            record_unexpected_failure(shared, job, &err);
        }
        Err(err) => {
            record_unexpected_failure(shared, job, &err);
        }
    }
}

fn handle_job_failure(
    shared: &QueueShared,
    job: &NewDownloadJob,
    stop: &StopSignal,
    err: LyraBooksError,
) {
    if let Ok(Some(existing)) = shared.repo.get_job(&job.job_id)
        && existing.status.is_terminal()
    {
        shared.emit_event(QueueEvent::QueueChanged);
        return;
    }

    let db_cancel_requested = shared
        .repo
        .is_cancel_requested(&job.job_id)
        .unwrap_or(false);
    let user_cancelled = stop.is_user_cancelled() || db_cancel_requested;

    // CRITICAL: Shutdown without user cancellation leaves the DB row non-terminal with
    // cancel_requested = 0 so requeue_inflight() resumes it cleanly on the next startup.
    if (stop.is_shutdown() || shared.shutdown_flag.load(Ordering::Acquire)) && !user_cancelled {
        tracing::info!(
            job_id = %job.job_id,
            "Download interrupted by shutdown; leaving non-terminal for restart recovery"
        );
        shared.emit_event(QueueEvent::ShutdownInterrupted {
            job_id: job.job_id.clone(),
        });
        return;
    }

    if user_cancelled || err.code == ErrorCode::DownloadCancelled {
        let failure = JobFailureDetails {
            error: if err.message.is_empty() {
                "Download cancelled by user".to_owned()
            } else {
                sanitize_for_logs(&err.message, 1000)
            },
            code: ErrorCode::DownloadCancelled,
            details: None,
            trace_log: None,
        };
        if !persisted(shared.repo.mark_error(&job.job_id, &failure), job) {
            return;
        }
        if let Some(ref audit) = shared.audit {
            let _ = audit.log_download(
                AuditEventType::DownloadCancelled,
                &job.book_id,
                &job.job_id,
                false,
                None,
            );
        }
        if let Ok(Some(rec)) = shared.repo.get_job(&job.job_id) {
            shared.emit_event(QueueEvent::Cancelled(rec));
        }
        return;
    }

    record_unexpected_failure(shared, job, &err);
}

fn record_unexpected_failure(shared: &QueueShared, job: &NewDownloadJob, err: &LyraBooksError) {
    let trace_log = write_error_trace(
        &shared.config.paths.download_error_log_dir,
        &job.job_id,
        &job.book_id,
        err,
    );
    let details = trace_log
        .as_ref()
        .map(|p| serde_json::json!({ "trace_log": p.to_string_lossy() }));

    let failure = JobFailureDetails {
        error: if err.message.is_empty() {
            "Download failed".to_owned()
        } else {
            sanitize_for_logs(&err.message, 1000)
        },
        code: err.code,
        details,
        trace_log,
    };

    if !persisted(shared.repo.mark_error(&job.job_id, &failure), job) {
        return;
    }
    if let Some(ref audit) = shared.audit {
        let _ = audit.log_download(
            AuditEventType::DownloadFailed,
            &job.book_id,
            &job.job_id,
            false,
            Some(serde_json::json!({ "code": err.code.as_str() })),
        );
    }
    if let Ok(Some(rec)) = shared.repo.get_job(&job.job_id) {
        shared.emit_event(QueueEvent::Failed(rec));
    }
}

fn handle_worker_loop_error(
    shared: &QueueShared,
    err: &LyraBooksError,
    last_logged: &mut Option<(String, Instant)>,
) {
    let signature = format!("{}:{}", err.code, sanitize_for_logs(&err.message, 200));
    let now = Instant::now();
    let should_log = match last_logged {
        Some((prev_sig, prev_at)) => {
            *prev_sig != signature || now.duration_since(*prev_at) >= WORKER_ERROR_LOG_COOLDOWN
        }
        None => true,
    };
    if should_log {
        let _ = write_error_trace(
            &shared.config.paths.download_error_log_dir,
            "worker",
            "worker",
            err,
        );
        tracing::error!(code = %err.code, error = %sanitize_for_logs(&err.message, 500), "Download worker loop error");
        *last_logged = Some((signature, now));
    }
}

fn write_error_trace(
    log_dir: &Path,
    job_id: &str,
    book_id: &str,
    err: &LyraBooksError,
) -> Option<PathBuf> {
    if let Err(dir_err) = fs::create_dir_all(log_dir) {
        tracing::warn!(error = %dir_err, "Failed to create error log directory");
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(log_dir, fs::Permissions::from_mode(0o700));
    }

    let prefix: String = job_id.chars().take(8).collect();
    let ts_ms = chrono::Utc::now().timestamp_millis();
    let unique = uuid::Uuid::new_v4().simple();
    let log_path = log_dir.join(format!("download-error-{prefix}-{ts_ms}-{unique}.log"));

    let mut body = String::new();
    body.push_str(&format!("timestamp={}\n", chrono::Utc::now().to_rfc3339()));
    body.push_str(&format!("job_id={}\n", sanitize_for_logs(job_id, 64)));
    body.push_str(&format!("book_id={}\n", sanitize_for_logs(book_id, 64)));
    body.push_str(&format!("code={}\n", err.code));
    body.push_str(&format!(
        "message={}\n",
        sanitize_for_logs(&err.message, 2000)
    ));
    if let Some(ref details) = err.details {
        let details_str = details.to_string();
        body.push_str(&format!(
            "details={}\n",
            sanitize_for_logs(&details_str, 2000)
        ));
    }

    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = match opts.open(&log_path) {
        Ok(f) => f,
        Err(io_err) => {
            tracing::warn!(error = %io_err, "Failed to open error trace file");
            return None;
        }
    };
    if let Err(io_err) = file.write_all(body.as_bytes()) {
        tracing::warn!(error = %io_err, "Failed to write error trace file");
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600));
    }

    Some(log_path)
}

/// Derive a dedicated sidecar lockfile path (`<db_path>.lock`) so locking does not
/// acquire a mandatory byte-range lock on the SQLite database file itself on Windows.
fn worker_lock_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_lock_uses_dedicated_sidecar_file() {
        let db = Path::new("/tmp/data/download_jobs.sqlite3");
        let lock = worker_lock_path(db);
        assert_eq!(lock, PathBuf::from("/tmp/data/download_jobs.sqlite3.lock"));
        assert_ne!(lock, db);
    }
}
