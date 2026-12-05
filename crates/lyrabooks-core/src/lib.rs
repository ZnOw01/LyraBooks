//! Core domain contracts, configuration, encrypted session vault,
//! persistent job repository, audit logging, and path containment.

pub mod audit;
pub mod config;
pub mod error;
pub mod files;
pub mod job_repo;
pub mod models;
pub mod output;
pub mod session_store;
pub mod validators;

pub use audit::{AuditEntry, AuditEventType, AuditLogger, AuditSeverity};
pub use config::{
    API_V2, AuditSettings, CacheSettings, DesktopPreferences, Environment, HttpSettings,
    LoggingSettings, LyraBooksConfig, MAX_RECENT_SEARCHES, PathSettings, QueueSettings,
    SecuritySettings, ServerSettings, SessionSettings, ThemeMode, UiLanguage,
    default_lyrabooks_config_dir,
};
pub use error::{ErrorCode, LyraBooksError, LyraBooksResult, ParseErrorCodeError};
pub use files::{MAX_FILENAME_BYTES, MAX_SLUG_CHARS, remove_accents, sanitize_filename, slugify};
pub use job_repo::{
    CancelOutcome, CancelResult, DEFAULT_TERMINAL_JOB_RETENTION, DownloadJobRepository, WorkerLock,
};
pub use models::{
    AuthStatus, BookMetadata, BookSummary, ChapterInfo, CookieRecord, DownloadFormat,
    DownloadJobRecord, JobCompletionResult, JobFailureDetails, JobProgressUpdate, JobStatus,
    NewDownloadJob, SearchScope, TocNode,
};
pub use output::{OutputGuard, STAGING_DIRNAME};
pub use session_store::{
    SessionStore, normalize_cookie_records_payload, normalize_cookie_records_value,
};
pub use validators::{
    DirectBookRef, MAX_BOOK_ID_LENGTH, MAX_PATH_LENGTH, MAX_URL_LENGTH, UrlValidatorConfig,
    host_matches_allowlist, is_dangerous_ip, parse_oreilly_url_or_isbn, sanitize_for_logs,
    validate_book_id, validate_file_path, validate_url_with_config,
};
