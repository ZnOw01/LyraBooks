//! Input validators for book IDs, O'Reilly direct URLs, URL SSRF protection,
//! file path traversal, and log injection sanitization.

use crate::error::{ErrorCode, LyraBooksError, LyraBooksResult};
use crate::models::BookSummary;
use percent_encoding::percent_decode_str;
use regex::Regex;
use std::collections::HashSet;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
use url::Url;

pub const MAX_BOOK_ID_LENGTH: usize = 50;
pub const MAX_URL_LENGTH: usize = 2048;
pub const MAX_PATH_LENGTH: usize = 4096;

static BOOK_URN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^urn:orm:book:[a-f0-9]{32}$").expect("valid regex"));
static ISBN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{9}[\dX]$|^\d{13}$").expect("valid regex"));
static OREILLY_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"learning\.oreilly\.com/library/view/([^/]+)/(\d{10,13})").expect("valid regex")
});
static PATH_TRAVERSAL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\.\.[\\/]|[\\/]\.\.|\.\.$)").expect("valid regex"));

const DANGEROUS_HOSTS: &[&str] = &[
    "localhost",
    "127.0.0.1",
    "127.0.0.01",
    "0177.0.0.1",
    "2130706433",
    "0.0.0.0",
    "::1",
    "[::1]",
    "0000:0000:0000:0000:0000:0000:0000:0001",
    "0:0:0:0:0:0:0:1",
];

/// Validate a book identifier (`urn:orm:book:<32-char-hex>` or 10/13-digit ISBN).
pub fn validate_book_id(book_id: &str) -> LyraBooksResult<String> {
    let trimmed = book_id.trim();
    if trimmed.is_empty() {
        return Err(LyraBooksError::new(
            ErrorCode::BookIdRequired,
            "Book ID cannot be empty",
        ));
    }
    if trimmed.len() > MAX_BOOK_ID_LENGTH {
        return Err(LyraBooksError::new(
            ErrorCode::InvalidBookId,
            format!("Book ID too long (max {MAX_BOOK_ID_LENGTH} chars)"),
        ));
    }
    let upper = trimmed.to_ascii_uppercase();
    if ISBN_RE.is_match(&upper) {
        return Ok(trimmed.to_owned());
    }
    if BOOK_URN_RE.is_match(trimmed) {
        return Ok(trimmed.to_ascii_lowercase());
    }
    Err(LyraBooksError::new(
        ErrorCode::InvalidBookId,
        "Invalid book ID format. Expected urn:orm:book:<32-char-hex> or a 10/13-digit ISBN",
    ))
}

/// Kind of direct book reference detected in the search box (`SearchBooksCard.tsx` parity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectBookRef {
    OreillyUrl(BookSummary),
    Isbn(BookSummary),
}

impl DirectBookRef {
    #[must_use]
    pub fn into_summary(self) -> BookSummary {
        match self {
            Self::OreillyUrl(summary) | Self::Isbn(summary) => summary,
        }
    }
}

/// Detect whether `query` is a direct O'Reilly book URL or a plain 10/13-digit ISBN.
#[must_use]
pub fn parse_oreilly_url_or_isbn(query: &str) -> Option<DirectBookRef> {
    let trimmed = query.trim();
    if let Some(caps) = OREILLY_URL_RE.captures(trimmed) {
        let slug = &caps[1];
        let isbn = &caps[2];
        let title = slug
            .split('-')
            .filter(|w| !w.is_empty())
            .map(capitalize_word)
            .collect::<Vec<_>>()
            .join(" ");
        return Some(DirectBookRef::OreillyUrl(BookSummary {
            id: isbn.to_owned(),
            title: if title.is_empty() {
                format!("ISBN {isbn}")
            } else {
                title
            },
            authors: Vec::new(),
            publishers: Vec::new(),
            cover_url: Some(format!(
                "https://learning.oreilly.com/library/cover/{isbn}/"
            )),
            isbn: Some(isbn.to_owned()),
            publication_date: None,
            virtual_pages: None,
            description: None,
        }));
    }

    let cleaned = trimmed.replace('-', "");
    if (cleaned.len() == 10 || cleaned.len() == 13) && cleaned.chars().all(|c| c.is_ascii_digit()) {
        return Some(DirectBookRef::Isbn(BookSummary {
            id: cleaned.clone(),
            title: format!("ISBN {cleaned}"),
            authors: Vec::new(),
            publishers: Vec::new(),
            cover_url: Some(format!(
                "https://learning.oreilly.com/library/cover/{cleaned}/"
            )),
            isbn: Some(cleaned),
            publication_date: None,
            virtual_pages: None,
            description: None,
        }));
    }

    None
}

fn capitalize_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// Configuration for SSRF URL validation (`allow_loopback_for_tests` is strictly
/// opt-in for local mock server integration tests).
#[derive(Debug, Clone, Default)]
pub struct UrlValidatorConfig {
    pub allowed_hosts: HashSet<String>,
    pub allow_loopback_for_tests: bool,
    pub resolve_dns: bool,
}

impl UrlValidatorConfig {
    #[must_use]
    pub fn with_allowed_hosts<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allowed_hosts: hosts
                .into_iter()
                .map(|s| s.into().trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            allow_loopback_for_tests: false,
            resolve_dns: true,
        }
    }
}

/// Validate a URL against SSRF and injection attacks.
pub fn validate_url_with_config(url_str: &str, cfg: &UrlValidatorConfig) -> LyraBooksResult<Url> {
    if url_str.is_empty() {
        return Err(LyraBooksError::bad_request("URL cannot be empty"));
    }
    if url_str.len() > MAX_URL_LENGTH {
        return Err(LyraBooksError::bad_request(format!(
            "URL too long (max {MAX_URL_LENGTH} chars)"
        )));
    }
    let parsed = Url::parse(url_str)
        .map_err(|e| LyraBooksError::bad_request(format!("Invalid URL: {e}")))?;

    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(LyraBooksError::bad_request(format!(
            "URL scheme '{scheme}' not allowed. Use http or https."
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(LyraBooksError::bad_request(
            "URL must not contain credentials (user:pass@host)",
        ));
    }
    let host_raw = parsed
        .host_str()
        .ok_or_else(|| LyraBooksError::bad_request("URL must have a hostname"))?;
    let host_norm: String = host_raw.nfkc().collect::<String>().to_ascii_lowercase();
    let host_unbracketed = host_norm.trim_start_matches('[').trim_end_matches(']');

    if host_unbracketed.starts_with("xn--") || host_unbracketed.contains(".xn--") {
        return Err(LyraBooksError::bad_request(
            "URL hostname contains IDN/punycode characters (not allowed)",
        ));
    }

    let is_loopback_host = is_loopback_literal(host_unbracketed);

    if !cfg.allow_loopback_for_tests {
        if DANGEROUS_HOSTS.contains(&host_norm.as_str())
            || DANGEROUS_HOSTS.contains(&host_unbracketed)
        {
            return Err(LyraBooksError::bad_request(format!(
                "URL hostname '{host_raw}' is not allowed (localhost/private)"
            )));
        }
        if let Ok(ip) = host_unbracketed.parse::<IpAddr>()
            && is_dangerous_ip(ip)
        {
            return Err(LyraBooksError::bad_request(format!(
                "URL IP address '{host_raw}' is not allowed (private/reserved)"
            )));
        }
        if cfg.resolve_dns
            && let Ok(addrs) = (
                host_unbracketed,
                parsed.port_or_known_default().unwrap_or(443),
            )
                .to_socket_addrs()
        {
            for addr in addrs {
                if is_dangerous_ip(addr.ip()) {
                    return Err(LyraBooksError::bad_request(format!(
                        "URL hostname '{host_raw}' resolves to private/reserved IP '{}'",
                        addr.ip()
                    )));
                }
            }
        }
    } else if !is_loopback_host
        && let Ok(ip) = host_unbracketed.parse::<IpAddr>()
        && is_dangerous_ip(ip)
    {
        return Err(LyraBooksError::bad_request(format!(
            "URL IP address '{host_raw}' is not allowed (private/reserved)"
        )));
    }

    if !cfg.allowed_hosts.is_empty()
        && !host_matches_allowlist(host_unbracketed, &cfg.allowed_hosts)
    {
        return Err(LyraBooksError::bad_request(format!(
            "URL hostname '{host_raw}' not in allowed hosts list"
        )));
    }

    Ok(parsed)
}

/// Match `host` against exact hostnames or `.subdomain` suffixes.
#[must_use]
pub fn host_matches_allowlist(host: &str, allowed_hosts: &HashSet<String>) -> bool {
    let h = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    allowed_hosts.iter().any(|allowed| {
        let a = allowed.trim_start_matches('.').to_ascii_lowercase();
        h == a || h.ends_with(&format!(".{a}"))
    })
}

fn is_loopback_literal(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[must_use]
pub fn is_dangerous_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_multicast()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_dangerous_ip(IpAddr::V4(v4)))
        }
    }
}

/// Validate a user-supplied file path against traversal, NUL bytes, and optional base containment.
pub fn validate_file_path(
    path: &str,
    base_dir: Option<&Path>,
    must_exist: bool,
) -> LyraBooksResult<PathBuf> {
    if path.is_empty() {
        return Err(LyraBooksError::new(
            ErrorCode::PathRequired,
            "File path cannot be empty",
        ));
    }
    if path.len() > MAX_PATH_LENGTH {
        return Err(LyraBooksError::bad_request(format!(
            "Path too long (max {MAX_PATH_LENGTH} chars)"
        )));
    }
    if path.contains('\0') {
        return Err(LyraBooksError::bad_request("Path contains null bytes"));
    }
    if PATH_TRAVERSAL_RE.is_match(path) {
        return Err(LyraBooksError::new(
            ErrorCode::PathOutsideOutputDir,
            "Path contains directory traversal attempt",
        ));
    }
    let decoded = percent_decode_str(path).decode_utf8_lossy();
    if decoded != path && PATH_TRAVERSAL_RE.is_match(&decoded) {
        return Err(LyraBooksError::new(
            ErrorCode::PathOutsideOutputDir,
            "Path contains URL-encoded directory traversal attempt",
        ));
    }

    let resolved = if let Some(base) = base_dir {
        let base_resolved = std::fs::canonicalize(base).map_err(|_| {
            LyraBooksError::new(ErrorCode::PathNotFound, "Base directory does not exist")
        })?;
        let candidate = base_resolved.join(path);
        let canonical = std::fs::canonicalize(&candidate)
            .map_err(|_| LyraBooksError::new(ErrorCode::PathNotFound, "File does not exist"))?;
        if !canonical.starts_with(&base_resolved) {
            return Err(LyraBooksError::new(
                ErrorCode::PathOutsideOutputDir,
                "Path escapes base directory",
            ));
        }
        canonical
    } else {
        let p = PathBuf::from(path);
        if must_exist {
            std::fs::canonicalize(&p)
                .map_err(|_| LyraBooksError::new(ErrorCode::PathNotFound, "File does not exist"))?
        } else {
            p
        }
    };

    if must_exist && !resolved.exists() {
        return Err(LyraBooksError::new(
            ErrorCode::PathNotFound,
            "File does not exist",
        ));
    }

    Ok(resolved)
}

/// Sanitize text for safe logging (strips newlines, NUL bytes, truncates to `max_length`).
#[must_use]
pub fn sanitize_for_logs(text: &str, max_length: usize) -> String {
    let cleaned: String = text
        .replace(['\n', '\r'], " ")
        .chars()
        .filter(|&c| c != '\0')
        .collect();
    if cleaned.len() <= max_length {
        return cleaned;
    }
    if max_length <= 3 {
        let mut end = max_length;
        while end > 0 && !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        return cleaned[..end].to_owned();
    }
    let mut end = max_length - 3;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &cleaned[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_id_validation() {
        assert_eq!(validate_book_id("9781098150624").unwrap(), "9781098150624");
        assert_eq!(validate_book_id("012345678X").unwrap(), "012345678X");
        assert_eq!(
            validate_book_id("urn:orm:book:0123456789ABCDEF0123456789ABCDEF").unwrap(),
            "urn:orm:book:0123456789abcdef0123456789abcdef"
        );
        assert!(validate_book_id("").is_err());
        assert!(validate_book_id("not-a-book").is_err());
        assert!(validate_book_id("urn:orm:book:short").is_err());
    }

    #[test]
    fn parse_direct_url_and_isbn() {
        let url_ref = parse_oreilly_url_or_isbn(
            "https://learning.oreilly.com/library/view/rust-for-rustaceans/9781718501850/ch01.xhtml",
        )
        .expect("should parse O'Reilly URL");
        match url_ref {
            DirectBookRef::OreillyUrl(b) => {
                assert_eq!(b.id, "9781718501850");
                assert_eq!(b.title, "Rust For Rustaceans");
                assert_eq!(
                    b.cover_url.as_deref(),
                    Some("https://learning.oreilly.com/library/cover/9781718501850/")
                );
            }
            DirectBookRef::Isbn(_) => panic!("expected URL variant"),
        }

        let isbn_ref = parse_oreilly_url_or_isbn("978-1-098-15062-4").expect("should parse ISBN");
        match isbn_ref {
            DirectBookRef::Isbn(b) => {
                assert_eq!(b.id, "9781098150624");
                assert_eq!(b.title, "ISBN 9781098150624");
            }
            DirectBookRef::OreillyUrl(_) => panic!("expected ISBN variant"),
        }

        assert!(parse_oreilly_url_or_isbn("rust programming").is_none());
    }

    #[test]
    fn ssrf_url_checks() {
        let mut cfg = UrlValidatorConfig::with_allowed_hosts(["oreilly.com"]);
        cfg.resolve_dns = false;

        assert!(validate_url_with_config("https://learning.oreilly.com/api/v2/", &cfg).is_ok());
        assert!(validate_url_with_config("http://127.0.0.1:8080/api", &cfg).is_err());
        assert!(validate_url_with_config("https://localhost/test", &cfg).is_err());
        assert!(validate_url_with_config("https://user:pass@learning.oreilly.com/", &cfg).is_err());
        assert!(validate_url_with_config("https://xn--example.oreilly.com/", &cfg).is_err());
        assert!(validate_url_with_config("https://evil.com/steal", &cfg).is_err());

        let mut test_cfg = UrlValidatorConfig::with_allowed_hosts(["127.0.0.1"]);
        test_cfg.allow_loopback_for_tests = true;
        assert!(validate_url_with_config("http://127.0.0.1:12345/api/v2/", &test_cfg).is_ok());
    }
}
