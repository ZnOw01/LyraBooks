//! Persistent SQLite-backed download job repository (`download_jobs`) and
//! non-blocking worker singleton lock (`flock` on Unix, `File::try_lock` on non-Unix).

use crate::config::{ensure_secure_dir, set_mode_0600};
use crate::error::{ErrorCode, LyraBooksError, LyraBooksResult};
use crate::models::{
    DownloadFormat, DownloadJobRecord, JobCompletionResult, JobFailureDetails, JobProgressUpdate,
    JobStatus, NewDownloadJob,
};
use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
#[cfg(unix)]
use rustix::fs::{FlockOperation, flock};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const DEFAULT_TERMINAL_JOB_RETENTION: usize = 500;

/// Outcome of `DownloadJobRepository::request_cancel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    NotFound,
    AlreadyTerminal,
    TooLate,
    CancelledImmediately,
    CancelSignalled,
}

#[derive(Debug, Clone)]
pub struct CancelResult {
    pub outcome: CancelOutcome,
    pub job: Option<DownloadJobRecord>,
}

/// Non-blocking process singleton lock (`flock(LOCK_EX | LOCK_NB)` on Unix,
/// `File::try_lock()` on non-Unix).
#[derive(Debug)]
pub struct WorkerLock {
    file: File,
}

impl WorkerLock {
    /// Try to acquire an exclusive non-blocking lock on `lock_path`.
    pub fn try_acquire(lock_path: &Path) -> LyraBooksResult<Self> {
        if let Some(parent) = lock_path.parent() {
            ensure_secure_dir(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)
            .map_err(|e| {
                LyraBooksError::internal(format!(
                    "Cannot open worker lock file {}: {e}",
                    lock_path.display()
                ))
            })?;

        #[cfg(unix)]
        flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::DownloadWorkerError,
                format!(
                    "A download queue worker is already active for {}: {e}",
                    lock_path.display()
                ),
            )
        })?;

        #[cfg(not(unix))]
        file.try_lock().map_err(|e| {
            LyraBooksError::new(
                ErrorCode::DownloadWorkerError,
                format!(
                    "A download queue worker is already active for {}: {e}",
                    lock_path.display()
                ),
            )
        })?;

        Ok(Self { file })
    }
}

impl Drop for WorkerLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = flock(&self.file, FlockOperation::Unlock);
        #[cfg(not(unix))]
        let _ = self.file.unlock();
    }
}

/// Persistent SQLite repository for `download_jobs` (`SPEC.md` §3.4).
#[derive(Debug)]
pub struct DownloadJobRepository {
    db_path: PathBuf,
    terminal_job_retention: usize,
    connection: Mutex<Connection>,
}

impl DownloadJobRepository {
    /// Open or create the download queue SQLite database with WAL mode and schema migration.
    pub fn open(
        db_path: impl Into<PathBuf>,
        terminal_job_retention: usize,
    ) -> LyraBooksResult<Self> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent() {
            ensure_secure_dir(parent)?;
        }
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=30000;
             PRAGMA synchronous=NORMAL;",
        )?;
        let repo = Self {
            db_path,
            terminal_job_retention,
            connection: Mutex::new(conn),
        };
        repo.initialize()?;
        Ok(repo)
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn initialize(&self) -> LyraBooksResult<()> {
        let conn = self.connection.lock();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS download_jobs (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL UNIQUE,
                book_id TEXT NOT NULL,
                formats_json TEXT NOT NULL,
                chapters_json TEXT,
                output_dir TEXT NOT NULL,
                skip_images INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                percentage INTEGER,
                message TEXT,
                eta_seconds INTEGER,
                current_chapter INTEGER,
                total_chapters INTEGER,
                chapter_title TEXT,
                title TEXT,
                epub TEXT,
                pdf_json TEXT,
                error TEXT,
                code TEXT,
                details_json TEXT,
                trace_log TEXT,
                cancel_requested INTEGER NOT NULL DEFAULT 0,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                started_at REAL,
                finished_at REAL
            );
            CREATE INDEX IF NOT EXISTS idx_download_jobs_status_seq ON download_jobs(status, seq);
            CREATE INDEX IF NOT EXISTS idx_download_jobs_job_id ON download_jobs(job_id);",
        )?;
        self.prune_terminal_jobs_conn(&conn)?;
        set_mode_0600(&self.db_path)?;
        Ok(())
    }

    /// Atomically enqueue `job` if `count_queued < max_queued_jobs`.
    pub fn enqueue_job(
        &self,
        job: &NewDownloadJob,
        max_queued_jobs: usize,
    ) -> LyraBooksResult<DownloadJobRecord> {
        let now = now_f64();
        let formats_json =
            serde_json::to_string(&job.formats.iter().map(|f| f.as_str()).collect::<Vec<_>>())?;
        let chapters_json = job
            .selected_chapters
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let output_dir_str = job.output_dir.to_string_lossy().into_owned();

        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let queued_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM download_jobs WHERE status = 'queued'",
            [],
            |r| r.get(0),
        )?;
        if queued_count as usize >= max_queued_jobs {
            tx.commit()?;
            return Err(LyraBooksError::new(
                ErrorCode::DownloadQueueFull,
                format!("Download queue is full (max {max_queued_jobs} queued jobs)"),
            ));
        }

        tx.execute(
            "INSERT INTO download_jobs (
                job_id, book_id, formats_json, chapters_json, output_dir, skip_images,
                status, percentage, message, cancel_requested, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', 0, 'Queued', 0, ?7, ?8)",
            params![
                job.job_id,
                job.book_id,
                formats_json,
                chapters_json,
                output_dir_str,
                i32::from(job.skip_images),
                now,
                now,
            ],
        )?;

        let record = get_by_id_conn(&tx, &job.job_id)?
            .ok_or_else(|| LyraBooksError::internal("Inserted download job missing"))?;
        tx.commit()?;
        Ok(record)
    }

    /// Recover non-terminal jobs on startup:
    /// - `cancel_requested = 1` -> `cancelled` (`download_cancelled`)
    /// - `cancel_requested = 0` -> reset to `queued` (`Requeued after restart`)
    /// - prune terminal rows past `terminal_job_retention`
    pub fn requeue_inflight(&self) -> LyraBooksResult<()> {
        let now = now_f64();
        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        tx.execute(
            "UPDATE download_jobs SET
                status = 'cancelled',
                error = COALESCE(error, 'Download cancelled before restart'),
                code = COALESCE(code, 'download_cancelled'),
                message = COALESCE(message, 'Cancelled'),
                finished_at = COALESCE(finished_at, ?1),
                updated_at = ?2
             WHERE status NOT IN ('completed', 'error', 'cancelled')
               AND cancel_requested = 1",
            params![now, now],
        )?;

        tx.execute(
            "UPDATE download_jobs SET
                status = 'queued',
                percentage = 0,
                eta_seconds = NULL,
                current_chapter = NULL,
                total_chapters = NULL,
                chapter_title = NULL,
                message = 'Requeued after restart',
                started_at = NULL,
                updated_at = ?1,
                cancel_requested = 0
             WHERE status NOT IN ('completed', 'error', 'cancelled')
               AND cancel_requested = 0",
            params![now],
        )?;

        self.prune_terminal_jobs_conn(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Atomically claim the oldest `queued` job with `cancel_requested = 0` inside `BEGIN IMMEDIATE`.
    pub fn claim_next_queued(&self) -> LyraBooksResult<Option<NewDownloadJob>> {
        let now = now_f64();
        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let cancelled = tx.execute(
            "UPDATE download_jobs SET
                status = 'cancelled',
                message = 'Cancelled',
                error = 'Download cancelled by user',
                code = 'download_cancelled',
                finished_at = ?1,
                updated_at = ?2
             WHERE status = 'queued' AND cancel_requested = 1",
            params![now, now],
        )?;
        if cancelled > 0 {
            self.prune_terminal_jobs_conn(&tx)?;
        }

        let next_job_id: Option<String> = tx
            .query_row(
                "SELECT job_id FROM download_jobs
                 WHERE status = 'queued' AND cancel_requested = 0
                 ORDER BY seq ASC
                 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;

        let Some(job_id) = next_job_id else {
            tx.commit()?;
            return Ok(None);
        };

        let updated = tx.execute(
            "UPDATE download_jobs
             SET status = 'starting',
                 updated_at = ?1,
                 started_at = COALESCE(started_at, ?2),
                 message = NULL
             WHERE job_id = ?3 AND status = 'queued' AND cancel_requested = 0",
            params![now, now, job_id],
        )?;
        if updated != 1 {
            tx.rollback()?;
            return Ok(None);
        }

        let claimed = get_by_id_conn(&tx, &job_id)?
            .ok_or_else(|| LyraBooksError::internal("Claimed job missing"))?;
        tx.commit()?;

        Ok(Some(NewDownloadJob {
            job_id: claimed.job_id,
            book_id: claimed.book_id,
            formats: claimed.formats,
            selected_chapters: claimed.selected_chapters,
            output_dir: claimed.output_dir,
            skip_images: claimed.skip_images,
        }))
    }

    /// Update progress for a non-terminal job.
    pub fn update_progress(
        &self,
        job_id: &str,
        progress: &JobProgressUpdate,
    ) -> LyraBooksResult<bool> {
        let now = now_f64();
        let conn = self.connection.lock();
        let message = if progress.message.is_empty() {
            None
        } else {
            Some(progress.message.as_str())
        };
        let current_ch = (progress.current_chapter > 0).then_some(progress.current_chapter as i64);
        let total_ch = (progress.total_chapters > 0).then_some(progress.total_chapters as i64);
        let chapter_title = if progress.chapter_title.is_empty() {
            None
        } else {
            Some(progress.chapter_title.as_str())
        };
        let eta = progress.eta_seconds.map(|s| s as i64);

        let rows = conn.execute(
            "UPDATE download_jobs SET
                status = ?1,
                percentage = ?2,
                message = ?3,
                eta_seconds = ?4,
                current_chapter = ?5,
                total_chapters = ?6,
                chapter_title = ?7,
                updated_at = ?8,
                error = NULL,
                code = NULL,
                details_json = NULL,
                trace_log = NULL
             WHERE job_id = ?9 AND cancel_requested = 0
               AND status NOT IN ('completed', 'error', 'cancelled', 'finalizing')",
            params![
                progress.status.as_str(),
                i64::from(progress.percentage),
                message,
                eta,
                current_ch,
                total_ch,
                chapter_title,
                now,
                job_id,
            ],
        )?;
        Ok(rows > 0)
    }

    /// Transition an active non-cancelled job into `finalizing` (the durable point of no return).
    pub fn mark_finalizing(&self, job_id: &str) -> LyraBooksResult<bool> {
        let now = now_f64();
        let conn = self.connection.lock();
        let rows = conn.execute(
            "UPDATE download_jobs SET
                status = 'finalizing',
                percentage = MAX(COALESCE(percentage, 0), 95),
                updated_at = ?1
             WHERE job_id = ?2
               AND cancel_requested = 0
               AND status NOT IN ('completed', 'error', 'cancelled')",
            params![now, job_id],
        )?;
        Ok(rows > 0)
    }

    /// Mark a job completed ONLY if `cancel_requested = 0` and not already terminal.
    pub fn mark_completed(
        &self,
        job_id: &str,
        result: &JobCompletionResult,
    ) -> LyraBooksResult<bool> {
        let now = now_f64();
        let epub_str = result
            .epub
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let pdf_json = if result.pdf.is_empty() {
            None
        } else {
            let paths: Vec<String> = result
                .pdf
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            Some(serde_json::to_string(&paths)?)
        };

        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = tx.execute(
            "UPDATE download_jobs SET
                status = 'completed',
                percentage = 100,
                message = 'Completed',
                title = ?1,
                epub = ?2,
                pdf_json = ?3,
                error = NULL,
                code = NULL,
                details_json = NULL,
                trace_log = NULL,
                cancel_requested = 0,
                finished_at = ?4,
                updated_at = ?5
             WHERE job_id = ?6
               AND cancel_requested = 0
               AND status NOT IN ('completed', 'error', 'cancelled')",
            params![result.title, epub_str, pdf_json, now, now, job_id],
        )?;
        if rows == 0 {
            tx.commit()?;
            return Ok(false);
        }
        self.prune_terminal_jobs_conn(&tx)?;
        tx.commit()?;
        Ok(true)
    }

    /// Mark a job failed (or cancelled if `failure.code == ErrorCode::DownloadCancelled`).
    pub fn mark_error(&self, job_id: &str, failure: &JobFailureDetails) -> LyraBooksResult<bool> {
        let now = now_f64();
        let status = if failure.code == ErrorCode::DownloadCancelled {
            JobStatus::Cancelled.as_str()
        } else {
            JobStatus::Error.as_str()
        };
        let details_json = failure
            .details
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let trace_str = failure
            .trace_log
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());

        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = tx.execute(
            "UPDATE download_jobs SET
                status = ?1,
                error = ?2,
                code = ?3,
                details_json = ?4,
                trace_log = ?5,
                finished_at = ?6,
                updated_at = ?7,
                message = NULL
             WHERE job_id = ?8
               AND status NOT IN ('completed', 'error', 'cancelled')",
            params![
                status,
                failure.error,
                failure.code.as_str(),
                details_json,
                trace_str,
                now,
                now,
                job_id,
            ],
        )?;
        if rows == 0 {
            tx.commit()?;
            return Ok(false);
        }
        self.prune_terminal_jobs_conn(&tx)?;
        tx.commit()?;
        Ok(true)
    }

    /// Mark an active job as cancelled after worker aborts.
    pub fn mark_cancelled(&self, job_id: &str, message: Option<&str>) -> LyraBooksResult<bool> {
        let now = now_f64();
        let msg = message.unwrap_or("Cancelled");
        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = tx.execute(
            "UPDATE download_jobs SET
                status = 'cancelled',
                message = ?1,
                error = COALESCE(error, 'Download cancelled by user'),
                code = COALESCE(code, 'download_cancelled'),
                cancel_requested = 1,
                finished_at = COALESCE(finished_at, ?2),
                updated_at = ?3
             WHERE job_id = ?4
               AND status NOT IN ('completed', 'error', 'cancelled')",
            params![msg, now, now, job_id],
        )?;
        if rows == 0 {
            tx.commit()?;
            return Ok(false);
        }
        self.prune_terminal_jobs_conn(&tx)?;
        tx.commit()?;
        Ok(true)
    }

    /// Request user cancellation (`SPEC.md` §3.4 state machine).
    pub fn request_cancel(&self, job_id: &str) -> LyraBooksResult<CancelResult> {
        let now = now_f64();
        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(existing) = get_by_id_conn(&tx, job_id)? else {
            tx.commit()?;
            return Ok(CancelResult {
                outcome: CancelOutcome::NotFound,
                job: None,
            });
        };

        if existing.status.is_terminal() {
            tx.commit()?;
            return Ok(CancelResult {
                outcome: CancelOutcome::AlreadyTerminal,
                job: Some(existing),
            });
        }

        if existing.status == JobStatus::Finalizing {
            tx.commit()?;
            return Ok(CancelResult {
                outcome: CancelOutcome::TooLate,
                job: Some(existing),
            });
        }

        if existing.status == JobStatus::Queued {
            tx.execute(
                "UPDATE download_jobs SET
                    status = 'cancelled',
                    message = 'Cancelled',
                    error = 'Download cancelled by user',
                    code = 'download_cancelled',
                    cancel_requested = 1,
                    finished_at = ?1,
                    updated_at = ?2
                 WHERE job_id = ?3 AND status = 'queued'",
                params![now, now, job_id],
            )?;
            self.prune_terminal_jobs_conn(&tx)?;
            let updated = get_by_id_conn(&tx, job_id)?;
            tx.commit()?;
            return Ok(CancelResult {
                outcome: CancelOutcome::CancelledImmediately,
                job: updated,
            });
        }

        let msg = if existing.message.is_empty() {
            "Cancel requested".to_owned()
        } else {
            existing.message.clone()
        };
        tx.execute(
            "UPDATE download_jobs SET
                cancel_requested = 1,
                message = ?1,
                updated_at = ?2
             WHERE job_id = ?3
               AND status NOT IN ('completed', 'error', 'cancelled')",
            params![msg, now, job_id],
        )?;
        let updated = get_by_id_conn(&tx, job_id)?;
        tx.commit()?;
        Ok(CancelResult {
            outcome: CancelOutcome::CancelSignalled,
            job: updated,
        })
    }

    pub fn is_cancel_requested(&self, job_id: &str) -> LyraBooksResult<bool> {
        let conn = self.connection.lock();
        let flag: Option<i64> = conn
            .query_row(
                "SELECT cancel_requested FROM download_jobs WHERE job_id = ?1 LIMIT 1",
                [job_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(flag.unwrap_or(0) != 0)
    }

    pub fn get_job(&self, job_id: &str) -> LyraBooksResult<Option<DownloadJobRecord>> {
        let conn = self.connection.lock();
        get_by_id_conn(&conn, job_id)
    }

    pub fn get_latest(&self) -> LyraBooksResult<Option<DownloadJobRecord>> {
        let conn = self.connection.lock();
        let mut stmt = conn.prepare("SELECT * FROM download_jobs ORDER BY seq DESC LIMIT 1")?;
        let mut rows = stmt.query_map([], row_to_record)?;
        match rows.next() {
            Some(Ok(mut rec)) => {
                if rec.status == JobStatus::Queued {
                    rec.queue_position = Some(get_queue_position_conn(&conn, rec.seq)?);
                }
                Ok(Some(rec))
            }
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    pub fn get_latest_cancellable(&self) -> LyraBooksResult<Option<String>> {
        let conn = self.connection.lock();
        let active: Option<String> = conn
            .query_row(
                "SELECT job_id FROM download_jobs
                 WHERE status NOT IN ('completed', 'error', 'cancelled')
                   AND status <> 'queued'
                 ORDER BY seq DESC
                 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if active.is_some() {
            return Ok(active);
        }
        let queued: Option<String> = conn
            .query_row(
                "SELECT job_id FROM download_jobs
                 WHERE status NOT IN ('completed', 'error', 'cancelled')
                 ORDER BY seq DESC
                 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(queued)
    }

    pub fn list_recent(&self, limit: usize) -> LyraBooksResult<Vec<DownloadJobRecord>> {
        let conn = self.connection.lock();
        // One snapshot: recent rows form a contiguous suffix of the FIFO queue.
        let mut stmt = conn.prepare_cached(
            "SELECT *, (SELECT COUNT(*) FROM download_jobs WHERE status = 'queued') AS queued_count
             FROM download_jobs ORDER BY seq DESC LIMIT ?1",
        )?;
        let mut rows = stmt.query([i64::try_from(limit).unwrap_or(i64::MAX)])?;
        let mut records = Vec::new();
        let mut newer_queued = 0;
        while let Some(row) = rows.next()? {
            let mut record = row_to_record(row)?;
            if record.status == JobStatus::Queued {
                record.queue_position = Some(row.get::<_, u32>("queued_count")? - newer_queued);
                newer_queued += 1;
            }
            records.push(record);
        }
        Ok(records)
    }

    pub fn count_queued(&self) -> LyraBooksResult<usize> {
        let conn = self.connection.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM download_jobs WHERE status = 'queued'",
            [],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    pub fn count_active(&self) -> LyraBooksResult<usize> {
        let conn = self.connection.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM download_jobs
             WHERE status NOT IN ('completed', 'error', 'cancelled')
               AND status <> 'queued'",
            [],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    fn prune_terminal_jobs_conn(&self, conn: &Connection) -> LyraBooksResult<()> {
        if self.terminal_job_retention == 0 {
            return Ok(());
        }
        conn.execute(
            "DELETE FROM download_jobs
             WHERE seq IN (
                SELECT seq FROM download_jobs
                WHERE status IN ('completed', 'error', 'cancelled')
                ORDER BY finished_at DESC, seq DESC
                LIMIT -1 OFFSET ?1
             )",
            [self.terminal_job_retention as i64],
        )?;
        Ok(())
    }
}

fn get_by_id_conn(conn: &Connection, job_id: &str) -> LyraBooksResult<Option<DownloadJobRecord>> {
    let rec = conn
        .query_row(
            "SELECT * FROM download_jobs WHERE job_id = ?1 LIMIT 1",
            [job_id],
            row_to_record,
        )
        .optional()?;
    match rec {
        Some(mut r) => {
            if r.status == JobStatus::Queued {
                r.queue_position = Some(get_queue_position_conn(conn, r.seq)?);
            }
            Ok(Some(r))
        }
        None => Ok(None),
    }
}

fn get_queue_position_conn(conn: &Connection, seq: i64) -> LyraBooksResult<u32> {
    let pos: i64 = conn.query_row(
        "SELECT COUNT(*) FROM download_jobs WHERE status = 'queued' AND seq <= ?1",
        [seq],
        |r| r.get(0),
    )?;
    Ok(pos.max(1) as u32)
}

fn row_to_record(row: &Row<'_>) -> rusqlite::Result<DownloadJobRecord> {
    let formats_json: String = row.get("formats_json")?;
    let formats_raw: Vec<String> = serde_json::from_str(&formats_json).unwrap_or_default();
    let formats: Vec<DownloadFormat> = formats_raw
        .iter()
        .filter_map(|s| DownloadFormat::from_str(s).ok())
        .collect();
    let formats = if formats.is_empty() {
        vec![DownloadFormat::Epub]
    } else {
        formats
    };

    let chapters_json: Option<String> = row.get("chapters_json")?;
    let selected_chapters: Option<Vec<usize>> =
        chapters_json.and_then(|s| serde_json::from_str(&s).ok());

    let status_str: String = row.get("status")?;
    let status = JobStatus::from_str(&status_str).unwrap_or(JobStatus::Queued);

    let pdf_json: Option<String> = row.get("pdf_json")?;
    let pdf: Vec<String> = pdf_json
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let code_str: Option<String> = row.get("code")?;
    let code = code_str.and_then(|s| ErrorCode::from_str(&s).ok());

    let details_json: Option<String> = row.get("details_json")?;
    let details: Option<serde_json::Value> =
        details_json.and_then(|s| serde_json::from_str(&s).ok());

    Ok(DownloadJobRecord {
        seq: row.get("seq")?,
        job_id: row.get("job_id")?,
        book_id: row.get("book_id")?,
        formats,
        selected_chapters,
        output_dir: PathBuf::from(row.get::<_, String>("output_dir")?),
        skip_images: row.get::<_, i64>("skip_images")? != 0,
        status,
        percentage: row
            .get::<_, Option<i64>>("percentage")?
            .unwrap_or(0)
            .clamp(0, 100) as u8,
        message: row.get::<_, Option<String>>("message")?.unwrap_or_default(),
        eta_seconds: row
            .get::<_, Option<i64>>("eta_seconds")?
            .map(|v| v.max(0) as u64),
        current_chapter: row
            .get::<_, Option<i64>>("current_chapter")?
            .unwrap_or(0)
            .max(0) as usize,
        total_chapters: row
            .get::<_, Option<i64>>("total_chapters")?
            .unwrap_or(0)
            .max(0) as usize,
        chapter_title: row
            .get::<_, Option<String>>("chapter_title")?
            .unwrap_or_default(),
        title: row.get("title")?,
        epub: row.get("epub")?,
        pdf,
        error: row.get("error")?,
        code,
        details,
        trace_log: row.get("trace_log")?,
        cancel_requested: row.get::<_, i64>("cancel_requested")? != 0,
        queue_position: None,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        started_at: row.get("started_at")?,
        finished_at: row.get("finished_at")?,
    })
}

fn now_f64() -> f64 {
    Utc::now().timestamp_micros() as f64 / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn enqueue_capacity_claim_progress_and_complete() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("download_jobs.sqlite3");
        let repo = DownloadJobRepository::open(&db, 500).unwrap();

        let job1 = NewDownloadJob::create(
            "9781098150624",
            tmp.path(),
            vec![DownloadFormat::Epub],
            None,
            false,
        );
        let job2 = NewDownloadJob::create(
            "9781718501850",
            tmp.path(),
            vec![DownloadFormat::Pdf],
            Some(vec![0, 2]),
            true,
        );

        let r1 = repo.enqueue_job(&job1, 2).unwrap();
        assert_eq!(r1.status, JobStatus::Queued);
        assert_eq!(r1.queue_position, Some(1));

        let r2 = repo.enqueue_job(&job2, 2).unwrap();
        assert_eq!(r2.queue_position, Some(2));

        let job3 = NewDownloadJob::create(
            "9780000000001",
            tmp.path(),
            vec![DownloadFormat::Epub],
            None,
            false,
        );
        let full = repo.enqueue_job(&job3, 2).unwrap_err();
        assert_eq!(full.code, ErrorCode::DownloadQueueFull);

        let claimed = repo.claim_next_queued().unwrap().unwrap();
        assert_eq!(claimed.job_id, job1.job_id);
        assert_eq!(repo.count_active().unwrap(), 1);
        assert_eq!(repo.count_queued().unwrap(), 1);

        assert!(
            repo.update_progress(
                &job1.job_id,
                &JobProgressUpdate {
                    status: JobStatus::ProcessingChapters,
                    percentage: 50,
                    message: "Halfway".into(),
                    eta_seconds: Some(12),
                    current_chapter: 2,
                    total_chapters: 4,
                    chapter_title: "Ch 2".into(),
                }
            )
            .unwrap()
        );

        assert!(repo.mark_finalizing(&job1.job_id).unwrap());
        // Cannot cancel once finalizing
        let cancel_too_late = repo.request_cancel(&job1.job_id).unwrap();
        assert_eq!(cancel_too_late.outcome, CancelOutcome::TooLate);

        assert!(
            repo.mark_completed(
                &job1.job_id,
                &JobCompletionResult {
                    title: "Rust Book".into(),
                    epub: Some(tmp.path().join("rust.epub")),
                    pdf: vec![],
                }
            )
            .unwrap()
        );
        let done = repo.get_job(&job1.job_id).unwrap().unwrap();
        assert_eq!(done.status, JobStatus::Completed);
        assert_eq!(done.percentage, 100);
    }

    #[test]
    fn cancel_race_guard_and_restart_requeue() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("download_jobs.sqlite3");
        let repo = DownloadJobRepository::open(&db, 2).unwrap();

        let j_queued = NewDownloadJob::create(
            "9781098150624",
            tmp.path(),
            vec![DownloadFormat::Epub],
            None,
            false,
        );
        let j_active_cancel = NewDownloadJob::create(
            "9781718501850",
            tmp.path(),
            vec![DownloadFormat::Epub],
            None,
            false,
        );
        let j_active_resume = NewDownloadJob::create(
            "9781492052593",
            tmp.path(),
            vec![DownloadFormat::Pdf],
            None,
            false,
        );

        repo.enqueue_job(&j_queued, 10).unwrap();
        repo.enqueue_job(&j_active_cancel, 10).unwrap();
        repo.enqueue_job(&j_active_resume, 10).unwrap();

        // Cancel queued -> immediately cancelled
        let c1 = repo.request_cancel(&j_queued.job_id).unwrap();
        assert_eq!(c1.outcome, CancelOutcome::CancelledImmediately);

        // Claim j_active_cancel and request cancel while active -> cancel_requested = 1
        let claimed1 = repo.claim_next_queued().unwrap().unwrap();
        assert_eq!(claimed1.job_id, j_active_cancel.job_id);
        let c2 = repo.request_cancel(&j_active_cancel.job_id).unwrap();
        assert_eq!(c2.outcome, CancelOutcome::CancelSignalled);
        assert!(repo.is_cancel_requested(&j_active_cancel.job_id).unwrap());

        // mark_completed MUST refuse to complete a job with cancel_requested = 1
        assert!(
            !repo
                .mark_completed(
                    &j_active_cancel.job_id,
                    &JobCompletionResult {
                        title: "Should Not Complete".into(),
                        epub: None,
                        pdf: vec![],
                    }
                )
                .unwrap()
        );

        // Claim j_active_resume and simulate graceful shutdown (non-terminal, cancel_requested = 0)
        let claimed2 = repo.claim_next_queued().unwrap().unwrap();
        assert_eq!(claimed2.job_id, j_active_resume.job_id);

        // Simulate restart recovery
        repo.requeue_inflight().unwrap();
        let after_cancel = repo.get_job(&j_active_cancel.job_id).unwrap().unwrap();
        assert_eq!(after_cancel.status, JobStatus::Cancelled);

        let after_resume = repo.get_job(&j_active_resume.job_id).unwrap().unwrap();
        assert_eq!(after_resume.status, JobStatus::Queued);
        assert_eq!(after_resume.message, "Requeued after restart");
    }

    #[test]
    fn flock_worker_lock_is_exclusive_and_nonblocking() {
        let tmp = TempDir::new().unwrap();
        let lock_path = tmp.path().join("download_jobs.sqlite3");
        let lock1 = WorkerLock::try_acquire(&lock_path).unwrap();
        let lock2 = WorkerLock::try_acquire(&lock_path);
        assert!(lock2.is_err());
        drop(lock1);
        let lock3 = WorkerLock::try_acquire(&lock_path);
        assert!(lock3.is_ok());
    }

    #[test]
    fn list_recent_and_terminal_retention_pruning() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("download_jobs.sqlite3");
        let repo = DownloadJobRepository::open(&db, 2).unwrap();

        let mut ids = Vec::new();
        for i in 0..4 {
            let job = NewDownloadJob::create(
                format!("978109815062{i}"),
                tmp.path(),
                vec![DownloadFormat::Epub],
                None,
                false,
            );
            ids.push(job.job_id.clone());
            repo.enqueue_job(&job, 10).unwrap();
            let claimed = repo.claim_next_queued().unwrap().unwrap();
            assert!(
                repo.mark_completed(
                    &claimed.job_id,
                    &JobCompletionResult {
                        title: format!("Book {i}"),
                        epub: None,
                        pdf: vec![],
                    }
                )
                .unwrap()
            );
        }

        let recent = repo.list_recent(10).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].job_id, ids[3]);
        assert_eq!(recent[1].job_id, ids[2]);
    }

    #[test]
    fn late_progress_cannot_reopen_a_finalizing_or_cancelled_job() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("queue.sqlite3");
        let worker = DownloadJobRepository::open(&path, 500).unwrap();
        let other = DownloadJobRepository::open(&path, 500).unwrap();
        let progress = JobProgressUpdate {
            status: JobStatus::ProcessingChapters,
            percentage: 50,
            ..Default::default()
        };
        for cancel in [false, true] {
            let job = NewDownloadJob::create(
                "1234567890",
                tmp.path(),
                vec![DownloadFormat::Pdf],
                None,
                true,
            );
            worker.enqueue_job(&job, 5).unwrap();
            assert_eq!(
                worker.claim_next_queued().unwrap().unwrap().job_id,
                job.job_id
            );
            if cancel {
                assert_eq!(
                    other.request_cancel(&job.job_id).unwrap().outcome,
                    CancelOutcome::CancelSignalled
                );
            } else {
                assert!(other.mark_finalizing(&job.job_id).unwrap());
            }
            assert!(!worker.update_progress(&job.job_id, &progress).unwrap());
            let record = other.get_job(&job.job_id).unwrap().unwrap();
            if cancel {
                assert!(record.cancel_requested);
            } else {
                assert_eq!(record.status, JobStatus::Finalizing);
                assert_eq!(
                    other.request_cancel(&job.job_id).unwrap().outcome,
                    CancelOutcome::TooLate
                );
            }
        }
    }

    #[test]
    fn recent_limit_preserves_global_queue_positions_across_gaps() {
        let tmp = TempDir::new().unwrap();
        let repo = DownloadJobRepository::open(tmp.path().join("jobs.db"), 500).unwrap();
        for i in 0..6 {
            let job = NewDownloadJob::create(
                i.to_string(),
                tmp.path(),
                vec![DownloadFormat::Epub],
                None,
                false,
            );
            repo.enqueue_job(&job, 10).unwrap();
            if i == 3 || i == 5 {
                repo.request_cancel(&job.job_id).unwrap();
            }
        }
        let recent = repo.list_recent(4).unwrap();
        assert_eq!(
            recent.iter().map(|j| j.queue_position).collect::<Vec<_>>(),
            [None, Some(4), None, Some(3)]
        );
        assert!(repo.list_recent(0).unwrap().is_empty());
    }

    #[test]
    fn retention_keeps_the_latest_completion_not_the_newest_submission() {
        let tmp = TempDir::new().unwrap();
        let repo = DownloadJobRepository::open(tmp.path().join("jobs.db"), 1).unwrap();
        let first = NewDownloadJob::create("first", tmp.path(), vec![], None, false);
        let second = NewDownloadJob::create("second", tmp.path(), vec![], None, false);
        repo.enqueue_job(&first, 2).unwrap();
        repo.claim_next_queued().unwrap().unwrap();
        repo.enqueue_job(&second, 2).unwrap();
        repo.request_cancel(&second.job_id).unwrap();
        let done = JobCompletionResult {
            title: "First".into(),
            epub: None,
            pdf: vec![],
        };
        assert!(repo.mark_completed(&first.job_id, &done).unwrap());
        let recent = repo.list_recent(2).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].job_id, first.job_id);
        assert_eq!(recent[0].status, JobStatus::Completed);
    }
}
