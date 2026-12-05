//! Shared domain models and DTOs across `lyrabooks-core`, `lyrabooks-api`,
//! `lyrabooks-export`, `lyrabooks-queue`, and `lyrabooks-app`.

use crate::error::ErrorCode;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

/// Persisted browser cookie attributes.
///
/// The `Debug` implementation strictly redacts `value` so plaintext O'Reilly
/// session cookies (`orm-jwt`, `orm-rt`, `_abck`, `bm_*`) are never leaked into
/// logs or panic traces.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieRecord {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default = "default_cookie_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, alias = "httpOnly")]
    pub http_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<i64>,
    #[serde(default, alias = "sameSite", skip_serializing_if = "Option::is_none")]
    pub same_site: Option<String>,
}

fn default_cookie_path() -> String {
    "/".to_owned()
}

impl CookieRecord {
    /// Create a minimal cookie record with default attributes (`path = "/"`, etc.).
    #[must_use]
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            domain: None,
            path: "/".to_owned(),
            secure: false,
            http_only: false,
            expires: None,
            same_site: None,
        }
    }
}

impl fmt::Debug for CookieRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieRecord")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("expires", &self.expires)
            .field("same_site", &self.same_site)
            .finish()
    }
}

/// Session verification outcome returned by `AuthService`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    pub valid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// Search scope matching UI filter options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    #[default]
    All,
    Title,
    Author,
    Publisher,
}

/// Lightweight book entry returned by O'Reilly V2 search or direct URL/ISBN parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookSummary {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub publishers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isbn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Full book metadata retrieved from `/api/v2/epubs/urn:orm:book:<id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookMetadata {
    pub id: String,
    pub ourn: String,
    pub title: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub publishers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isbn: Option<String>,
    #[serde(default = "default_book_language")]
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapters_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_of_contents_url: Option<String>,
    #[serde(default)]
    pub spine: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
}

fn default_book_language() -> String {
    "en".to_owned()
}

/// Full chapter metadata returned by chapters endpoint & TOC ordering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChapterInfo {
    pub ourn: String,
    pub title: String,
    pub filename: String,
    pub content_url: String,
    #[serde(default)]
    pub images: Vec<String>,
    #[serde(default)]
    pub stylesheets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes_required: Option<f64>,
}

/// Hierarchical Table of Contents entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    #[serde(default)]
    pub children: Vec<TocNode>,
}

/// Supported export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DownloadFormat {
    #[serde(rename = "epub")]
    Epub,
    #[serde(rename = "pdf")]
    Pdf,
    #[serde(rename = "pdf-chapters")]
    PdfChapters,
}

impl DownloadFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Epub => "epub",
            Self::Pdf => "pdf",
            Self::PdfChapters => "pdf-chapters",
        }
    }

    /// EPUB always exports the full book; PDF formats support per-chapter selection.
    #[must_use]
    pub const fn supports_chapter_selection(self) -> bool {
        matches!(self, Self::Pdf | Self::PdfChapters)
    }
}

impl fmt::Display for DownloadFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DownloadFormat {
    type Err = ParseFormatError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "epub" => Ok(Self::Epub),
            "pdf" => Ok(Self::Pdf),
            "pdf-chapters" | "pdf_chapters" => Ok(Self::PdfChapters),
            _ => Err(ParseFormatError),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid download format")]
pub struct ParseFormatError;

/// Persistent download job lifecycle state (`SPEC.md` §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Starting,
    FetchingMetadata,
    FetchingChapters,
    DownloadingCover,
    ProcessingChapters,
    DownloadingAssets,
    GeneratingEpub,
    GeneratingPdf,
    GeneratingPdfChapters,
    Finalizing,
    Completed,
    Error,
    Cancelled,
}

impl JobStatus {
    pub const ALL: &'static [Self] = &[
        Self::Queued,
        Self::Starting,
        Self::FetchingMetadata,
        Self::FetchingChapters,
        Self::DownloadingCover,
        Self::ProcessingChapters,
        Self::DownloadingAssets,
        Self::GeneratingEpub,
        Self::GeneratingPdf,
        Self::GeneratingPdfChapters,
        Self::Finalizing,
        Self::Completed,
        Self::Error,
        Self::Cancelled,
    ];

    pub const TERMINAL: &'static [Self] = &[Self::Completed, Self::Error, Self::Cancelled];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::FetchingMetadata => "fetching_metadata",
            Self::FetchingChapters => "fetching_chapters",
            Self::DownloadingCover => "downloading_cover",
            Self::ProcessingChapters => "processing_chapters",
            Self::DownloadingAssets => "downloading_assets",
            Self::GeneratingEpub => "generating_epub",
            Self::GeneratingPdf => "generating_pdf",
            Self::GeneratingPdfChapters => "generating_pdf_chapters",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Error | Self::Cancelled)
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        !self.is_terminal() && !matches!(self, Self::Queued)
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JobStatus {
    type Err = ParseJobStatusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "queued" => Ok(Self::Queued),
            "starting" => Ok(Self::Starting),
            "fetching_metadata" => Ok(Self::FetchingMetadata),
            "fetching_chapters" => Ok(Self::FetchingChapters),
            "downloading_cover" => Ok(Self::DownloadingCover),
            "processing_chapters" => Ok(Self::ProcessingChapters),
            "downloading_assets" => Ok(Self::DownloadingAssets),
            "generating_epub" => Ok(Self::GeneratingEpub),
            "generating_pdf" => Ok(Self::GeneratingPdf),
            "generating_pdf_chapters" => Ok(Self::GeneratingPdfChapters),
            "finalizing" => Ok(Self::Finalizing),
            "completed" => Ok(Self::Completed),
            "error" => Ok(Self::Error),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(ParseJobStatusError),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid job status")]
pub struct ParseJobStatusError;

/// Parameters for creating/enqueueing a new download job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDownloadJob {
    pub job_id: String,
    pub book_id: String,
    pub formats: Vec<DownloadFormat>,
    pub selected_chapters: Option<Vec<usize>>,
    pub output_dir: PathBuf,
    pub skip_images: bool,
}

impl NewDownloadJob {
    /// Construct a new job with a freshly generated 32-char hex ID.
    #[must_use]
    pub fn create(
        book_id: impl Into<String>,
        output_dir: impl Into<PathBuf>,
        formats: Vec<DownloadFormat>,
        selected_chapters: Option<Vec<usize>>,
        skip_images: bool,
    ) -> Self {
        Self {
            job_id: uuid::Uuid::new_v4().simple().to_string(),
            book_id: book_id.into(),
            formats: if formats.is_empty() {
                vec![DownloadFormat::Epub]
            } else {
                formats
            },
            selected_chapters,
            output_dir: output_dir.into(),
            skip_images,
        }
    }
}

/// Incremental progress emitted by download orchestration and stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobProgressUpdate {
    pub status: JobStatus,
    pub percentage: u8,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<u64>,
    #[serde(default)]
    pub current_chapter: usize,
    #[serde(default)]
    pub total_chapters: usize,
    #[serde(default)]
    pub chapter_title: String,
}

impl Default for JobProgressUpdate {
    fn default() -> Self {
        Self {
            status: JobStatus::Queued,
            percentage: 0,
            message: String::new(),
            eta_seconds: None,
            current_chapter: 0,
            total_chapters: 0,
            chapter_title: String::new(),
        }
    }
}

/// Completed export artifacts attached when a job succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCompletionResult {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epub: Option<PathBuf>,
    #[serde(default)]
    pub pdf: Vec<PathBuf>,
}

/// Failure details attached when a job ends in `Error` or `Cancelled`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobFailureDetails {
    pub error: String,
    pub code: ErrorCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_log: Option<PathBuf>,
}

/// Full persisted snapshot of a row in `download_jobs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadJobRecord {
    pub seq: i64,
    pub job_id: String,
    pub book_id: String,
    pub formats: Vec<DownloadFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_chapters: Option<Vec<usize>>,
    pub output_dir: PathBuf,
    pub skip_images: bool,
    pub status: JobStatus,
    pub percentage: u8,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<u64>,
    pub current_chapter: usize,
    pub total_chapters: usize,
    pub chapter_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epub: Option<String>,
    #[serde(default)]
    pub pdf: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_log: Option<String>,
    pub cancel_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u32>,
    pub created_at: f64,
    pub updated_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_record_debug_redacts_value() {
        let cookie = CookieRecord::new("orm-jwt", "secret-token-value-12345");
        let debug_str = format!("{cookie:?}");
        assert!(debug_str.contains("orm-jwt"));
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains("secret-token-value-12345"));
    }

    #[test]
    fn job_status_terminal_and_roundtrip() {
        for &status in JobStatus::ALL {
            let s = status.as_str();
            assert_eq!(JobStatus::from_str(s).unwrap(), status);
        }
        assert!(JobStatus::Completed.is_terminal());
        assert!(JobStatus::Error.is_terminal());
        assert!(JobStatus::Cancelled.is_terminal());
        assert!(!JobStatus::Finalizing.is_terminal());
        assert!(!JobStatus::Queued.is_terminal());
        assert!(!JobStatus::Queued.is_active());
        assert!(JobStatus::Finalizing.is_active());
    }
}
