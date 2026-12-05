//! Error codes and structured error type for LyraBooks.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Machine-readable wire error codes matching `SPEC.md` §3.2 and `lyrabooks-i18n`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    InternalError,
    InvalidBookId,
    InvalidCookiesPayload,
    InvalidSessionAfterCookies,
    CookiesSaveFailed,
    BookChaptersFailed,
    BookFetchFailed,
    BookIdRequired,
    InvalidOutputDir,
    InvalidFormat,
    ChaptersNotSupportedForFormat,
    PathRequired,
    PathNotFound,
    PathOutsideOutputDir,
    RevealFailed,
    AuthRequired,
    SessionRejected,
    UpstreamBlocked,
    SearchFailed,
    JobNotFound,
    DownloadQueueFull,
    DownloadCancelled,
    DownloadFailed,
    DownloadWorkerError,
    NetworkError,
    Timeout,
}

impl ErrorCode {
    /// Complete slice of all error code variants for exhaustive testing and i18n checks.
    pub const ALL: &'static [Self] = &[
        Self::BadRequest,
        Self::InternalError,
        Self::InvalidBookId,
        Self::InvalidCookiesPayload,
        Self::InvalidSessionAfterCookies,
        Self::CookiesSaveFailed,
        Self::BookChaptersFailed,
        Self::BookFetchFailed,
        Self::BookIdRequired,
        Self::InvalidOutputDir,
        Self::InvalidFormat,
        Self::ChaptersNotSupportedForFormat,
        Self::PathRequired,
        Self::PathNotFound,
        Self::PathOutsideOutputDir,
        Self::RevealFailed,
        Self::AuthRequired,
        Self::SessionRejected,
        Self::UpstreamBlocked,
        Self::SearchFailed,
        Self::JobNotFound,
        Self::DownloadQueueFull,
        Self::DownloadCancelled,
        Self::DownloadFailed,
        Self::DownloadWorkerError,
        Self::NetworkError,
        Self::Timeout,
    ];

    /// Canonical wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::InternalError => "internal_error",
            Self::InvalidBookId => "invalid_book_id",
            Self::InvalidCookiesPayload => "invalid_cookies_payload",
            Self::InvalidSessionAfterCookies => "invalid_session_after_cookies",
            Self::CookiesSaveFailed => "cookies_save_failed",
            Self::BookChaptersFailed => "book_chapters_failed",
            Self::BookFetchFailed => "book_fetch_failed",
            Self::BookIdRequired => "book_id_required",
            Self::InvalidOutputDir => "invalid_output_dir",
            Self::InvalidFormat => "invalid_format",
            Self::ChaptersNotSupportedForFormat => "chapters_not_supported_for_format",
            Self::PathRequired => "path_required",
            Self::PathNotFound => "path_not_found",
            Self::PathOutsideOutputDir => "path_outside_output_dir",
            Self::RevealFailed => "reveal_failed",
            Self::AuthRequired => "auth_required",
            Self::SessionRejected => "session_rejected",
            Self::UpstreamBlocked => "upstream_blocked",
            Self::SearchFailed => "search_failed",
            Self::JobNotFound => "job_not_found",
            Self::DownloadQueueFull => "download_queue_full",
            Self::DownloadCancelled => "download_cancelled",
            Self::DownloadFailed => "download_failed",
            Self::DownloadWorkerError => "download_worker_error",
            Self::NetworkError => "network_error",
            Self::Timeout => "timeout",
        }
    }

    /// Suggested HTTP status mapping for API/UI error classification.
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            Self::BadRequest
            | Self::InvalidBookId
            | Self::InvalidCookiesPayload
            | Self::BookIdRequired
            | Self::InvalidOutputDir
            | Self::InvalidFormat
            | Self::ChaptersNotSupportedForFormat
            | Self::PathRequired => 400,
            Self::AuthRequired | Self::SessionRejected | Self::InvalidSessionAfterCookies => 401,
            Self::PathOutsideOutputDir => 403,
            Self::PathNotFound | Self::JobNotFound | Self::BookFetchFailed => 404,
            Self::DownloadCancelled => 409,
            Self::DownloadQueueFull | Self::UpstreamBlocked => 429,
            Self::Timeout => 504,
            Self::NetworkError | Self::SearchFailed | Self::BookChaptersFailed => 502,
            Self::InternalError
            | Self::CookiesSaveFailed
            | Self::RevealFailed
            | Self::DownloadFailed
            | Self::DownloadWorkerError => 500,
        }
    }

    /// Whether automatic transport-level retry is safe for this error code.
    /// Note: `UpstreamBlocked` and auth/validation errors are NEVER auto-retried.
    #[must_use]
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::NetworkError | Self::Timeout)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ErrorCode {
    type Err = ParseErrorCodeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "bad_request" => Ok(Self::BadRequest),
            "internal_error" => Ok(Self::InternalError),
            "invalid_book_id" => Ok(Self::InvalidBookId),
            "invalid_cookies_payload" => Ok(Self::InvalidCookiesPayload),
            "invalid_session_after_cookies" => Ok(Self::InvalidSessionAfterCookies),
            "cookies_save_failed" => Ok(Self::CookiesSaveFailed),
            "book_chapters_failed" => Ok(Self::BookChaptersFailed),
            "book_fetch_failed" => Ok(Self::BookFetchFailed),
            "book_id_required" => Ok(Self::BookIdRequired),
            "invalid_output_dir" => Ok(Self::InvalidOutputDir),
            "invalid_format" => Ok(Self::InvalidFormat),
            "chapters_not_supported_for_format" => Ok(Self::ChaptersNotSupportedForFormat),
            "path_required" => Ok(Self::PathRequired),
            "path_not_found" => Ok(Self::PathNotFound),
            "path_outside_output_dir" => Ok(Self::PathOutsideOutputDir),
            "reveal_failed" => Ok(Self::RevealFailed),
            "auth_required" => Ok(Self::AuthRequired),
            "session_rejected" => Ok(Self::SessionRejected),
            "upstream_blocked" => Ok(Self::UpstreamBlocked),
            "search_failed" => Ok(Self::SearchFailed),
            "job_not_found" => Ok(Self::JobNotFound),
            "download_queue_full" => Ok(Self::DownloadQueueFull),
            "download_cancelled" => Ok(Self::DownloadCancelled),
            "download_failed" => Ok(Self::DownloadFailed),
            "download_worker_error" => Ok(Self::DownloadWorkerError),
            "network_error" => Ok(Self::NetworkError),
            "timeout" => Ok(Self::Timeout),
            _ => Err(ParseErrorCodeError),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown error code")]
pub struct ParseErrorCodeError;

/// Domain error carrying a machine `ErrorCode`, a sanitized user-facing message,
/// and optional structured details.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyraBooksError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl LyraBooksError {
    /// Construct a new error with sanitized single-line message.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: sanitize_error_message(&message.into()),
            details: None,
        }
    }

    /// Attach structured JSON details to this error.
    #[must_use]
    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    #[must_use]
    pub const fn http_status(&self) -> u16 {
        self.code.http_status()
    }

    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        self.code.is_retryable()
    }

    #[must_use]
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::BadRequest, msg)
    }

    #[must_use]
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::InternalError, msg)
    }

    #[must_use]
    pub fn auth_required(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::AuthRequired, msg)
    }

    #[must_use]
    pub fn session_rejected(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::SessionRejected, msg)
    }

    #[must_use]
    pub fn upstream_blocked(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::UpstreamBlocked, msg)
    }

    #[must_use]
    pub fn cancelled(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::DownloadCancelled, msg)
    }

    #[must_use]
    pub fn network(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::NetworkError, msg)
    }

    #[must_use]
    pub fn timeout(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Timeout, msg)
    }
}

impl fmt::Display for LyraBooksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for LyraBooksError {}

impl From<rusqlite::Error> for LyraBooksError {
    fn from(err: rusqlite::Error) -> Self {
        Self::new(ErrorCode::InternalError, format!("database error: {err}"))
    }
}

impl From<std::io::Error> for LyraBooksError {
    fn from(err: std::io::Error) -> Self {
        Self::new(ErrorCode::InternalError, format!("I/O error: {err}"))
    }
}

impl From<serde_json::Error> for LyraBooksError {
    fn from(err: serde_json::Error) -> Self {
        Self::new(ErrorCode::BadRequest, format!("JSON parse error: {err}"))
    }
}

pub type LyraBooksResult<T> = Result<T, LyraBooksError>;

fn sanitize_error_message(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .filter(|c| *c != '\0')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() > 2000 {
        let mut end = 1997;
        while !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_27_error_codes_roundtrip() {
        assert_eq!(ErrorCode::ALL.len(), 27);
        let mut seen = HashSet::new();
        for &code in ErrorCode::ALL {
            let s = code.as_str();
            assert!(seen.insert(s), "duplicate wire code: {s}");
            assert_eq!(ErrorCode::from_str(s).unwrap(), code);
            let json = serde_json::to_string(&code).unwrap();
            assert_eq!(json, format!("\"{s}\""));
            let back: ErrorCode = serde_json::from_str(&json).unwrap();
            assert_eq!(back, code);
        }
    }

    #[test]
    fn upstream_blocked_is_not_retryable() {
        assert!(!ErrorCode::UpstreamBlocked.is_retryable());
        assert!(!ErrorCode::AuthRequired.is_retryable());
        assert!(!ErrorCode::SessionRejected.is_retryable());
        assert!(ErrorCode::NetworkError.is_retryable());
        assert!(ErrorCode::Timeout.is_retryable());
    }
}
