//! O'Reilly V2 book search and metadata service (with HTML fallback scraping
//! and 1200w high-resolution cover URL upgrade).

use crate::http_client::OreillyHttpClient;
use lyrabooks_core::{
    API_V2, BookMetadata, BookSummary, ErrorCode, LyraBooksError, LyraBooksResult, SearchScope,
    validate_book_id,
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::Value;
use std::sync::{Arc, LazyLock};

pub const MAX_SEARCH_QUERY_CHARS: usize = 200;

static COVER_WIDTH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/\d+w/?$").expect("valid cover width regex"));
static AUTHOR_Y_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+y\s+").expect("valid author conjunction regex"));

/// Format a book identifier as an O'Reilly URN (`urn:orm:book:<id>`).
#[must_use]
pub fn book_urn(book_id: &str) -> String {
    let trimmed = book_id.trim();
    if trimmed.to_ascii_lowercase().starts_with("urn:orm:book:") {
        trimmed.to_owned()
    } else {
        format!("urn:orm:book:{trimmed}")
    }
}

/// Upgrade an O'Reilly cover URL (`/library/cover/...` or `/covers/urn:orm:book:...`)
/// to high-resolution `/1200w/`.
#[must_use]
pub fn upgrade_cover_url(url: &str) -> String {
    if !url.contains("/library/cover/") && !url.contains("/covers/urn:orm:book:") {
        return url.to_owned();
    }
    let stripped = COVER_WIDTH_RE.replace(url, "");
    let trimmed = stripped.trim_end_matches('/');
    format!("{trimmed}/1200w/")
}

fn default_cover_url(base_url: &str, book_id: &str) -> String {
    format!(
        "{}/library/cover/{}/",
        base_url.trim_end_matches('/'),
        book_id
    )
}

/// Service for searching books and fetching full book metadata.
#[derive(Debug, Clone)]
pub struct BookService {
    http: Arc<OreillyHttpClient>,
}

impl BookService {
    #[must_use]
    pub fn new(http: Arc<OreillyHttpClient>) -> Self {
        Self { http }
    }

    /// Search O'Reilly V2 `/api/v2/search/`, filtering non-book formats, applying `scope`,
    /// and falling back to `/api/v2/epubs/urn:orm:book:<id>/` for direct IDs/URNs.
    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        scope: SearchScope,
    ) -> LyraBooksResult<Vec<BookSummary>> {
        let trimmed = query.trim();
        let char_count = trimmed.chars().count();
        if char_count == 0 || char_count > MAX_SEARCH_QUERY_CHARS {
            return Err(LyraBooksError::bad_request(format!(
                "Search query must be between 1 and {MAX_SEARCH_QUERY_CHARS} characters"
            )));
        }

        let limit = limit.clamp(1, 100);
        let encoded_query = utf8_percent_encode(trimmed, NON_ALPHANUMERIC).to_string();
        let url = format!("{API_V2}/search/?query={encoded_query}&limit={limit}");

        let data: Value = self
            .http
            .get_json(&url, true)
            .await
            .map_err(|e| map_service_error(e, ErrorCode::SearchFailed))?;

        let mut results = Vec::new();
        if let Some(items) = data.get("results").and_then(Value::as_array) {
            for item in items {
                if let Some(fmt) = item.get("content_format").and_then(Value::as_str)
                    && !fmt.is_empty()
                    && !fmt.to_ascii_lowercase().contains("book")
                {
                    continue;
                }

                let book_id = item
                    .get("archive_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        item.get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    });
                let Some(book_id) = book_id else {
                    continue;
                };

                let summary = BookSummary {
                    id: book_id.to_owned(),
                    title: item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown")
                        .to_owned(),
                    authors: string_list_field(item.get("authors")),
                    publishers: string_list_field(item.get("publishers")),
                    cover_url: item
                        .get("cover_url")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    isbn: item
                        .get("isbn")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    publication_date: item
                        .get("publication_date")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    virtual_pages: item
                        .get("virtual_pages")
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok()),
                    description: item
                        .get("description")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                };
                results.push(summary);
            }
        }

        let is_direct_id = (!trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()))
            || trimmed.to_ascii_lowercase().starts_with("urn:orm:book:");

        if results.is_empty() && is_direct_id {
            match self.fetch_epub_json(trimmed).await {
                Ok(epub_data) => {
                    if let Some(title) = epub_data
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        results.push(BookSummary {
                            id: trimmed.to_owned(),
                            title: title.to_owned(),
                            authors: string_list_field(epub_data.get("authors")),
                            publishers: string_list_field(epub_data.get("publishers")),
                            cover_url: Some(default_cover_url(self.http.base_url(), trimmed)),
                            isbn: epub_data
                                .get("isbn")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned),
                            publication_date: epub_data
                                .get("publication_date")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned),
                            virtual_pages: epub_data
                                .get("virtual_pages")
                                .and_then(Value::as_u64)
                                .and_then(|v| u32::try_from(v).ok()),
                            description: extract_description(&epub_data),
                        });
                    }
                }
                Err(err) if is_auth_or_block_error(&err) => return Err(err),
                Err(err) => {
                    tracing::debug!(error = %err, "EPUB fallback search failed");
                }
            }
        }

        if scope != SearchScope::All {
            let needle = trimmed.to_ascii_lowercase();
            results.retain(|book| match scope {
                SearchScope::All => true,
                SearchScope::Title => book.title.to_ascii_lowercase().contains(&needle),
                SearchScope::Author => book
                    .authors
                    .iter()
                    .any(|a| a.to_ascii_lowercase().contains(&needle)),
                SearchScope::Publisher => book
                    .publishers
                    .iter()
                    .any(|p| p.to_ascii_lowercase().contains(&needle)),
            });
        }

        Ok(results)
    }

    /// Fetch full metadata for `book_id`, querying `/api/v2/epubs/urn:orm:book:<id>/`
    /// and `/api/v2/search/?query=<id>&limit=1` concurrently, scraping HTML fallback pages
    /// when authors/publishers/cover are missing, and upgrading the cover URL to `1200w`.
    pub async fn get_metadata(&self, book_id: &str) -> LyraBooksResult<BookMetadata> {
        let validated_id = validate_book_id(book_id)?;

        let (search_res, epub_res) = tokio::join!(
            self.fetch_search_first(&validated_id),
            self.fetch_epub_json(&validated_id)
        );

        let epub_data = epub_res.map_err(|e| map_service_error(e, ErrorCode::BookFetchFailed))?;
        let search_data = match search_res {
            Ok(v) => v,
            Err(err) if is_auth_or_block_error(&err) => return Err(err),
            Err(err) => {
                tracing::debug!(error = %err, "Metadata search enrichment unavailable");
                Value::Null
            }
        };

        let mut authors = string_list_field(search_data.get("authors"));
        let mut publishers = string_list_field(search_data.get("publishers"));
        let mut cover_url = search_data
            .get("cover_url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if authors.is_empty() {
            authors = string_list_field(epub_data.get("authors"));
        }
        if publishers.is_empty() {
            publishers = string_list_field(epub_data.get("publishers"));
        }
        if cover_url.is_none() {
            cover_url = epub_data
                .get("cover_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }

        if authors.is_empty() || publishers.is_empty() || cover_url.is_none() {
            let (file_authors, file_publishers, file_cover) =
                self.extract_epub_html_metadata(&validated_id).await?;
            if authors.is_empty() && !file_authors.is_empty() {
                authors = file_authors;
            }
            if publishers.is_empty() && !file_publishers.is_empty() {
                publishers = file_publishers;
            }
            if cover_url.is_none() && file_cover.is_some() {
                cover_url = file_cover;
            }
        }

        let resolved_cover = match cover_url {
            Some(url) => Some(upgrade_cover_url(&url)),
            None => Some(upgrade_cover_url(&default_cover_url(
                self.http.base_url(),
                &validated_id,
            ))),
        };

        Ok(BookMetadata {
            id: validated_id,
            ourn: epub_data
                .get("ourn")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            title: epub_data
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Unknown")
                .to_owned(),
            authors,
            publishers,
            description: extract_description(&epub_data),
            cover_url: resolved_cover,
            isbn: epub_data
                .get("isbn")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            language: epub_data
                .get("language")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("en")
                .to_owned(),
            publication_date: epub_data
                .get("publication_date")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            virtual_pages: epub_data
                .get("virtual_pages")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            chapters_url: epub_data
                .get("chapters")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            table_of_contents_url: epub_data
                .get("table_of_contents")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            spine: string_or_list_field(epub_data.get("spine")),
            files: string_or_list_field(epub_data.get("files")),
        })
    }

    async fn fetch_search_first(&self, book_id: &str) -> LyraBooksResult<Value> {
        let encoded = utf8_percent_encode(book_id, NON_ALPHANUMERIC).to_string();
        let url = format!("{API_V2}/search/?query={encoded}&limit=1");
        let data: Value = self.http.get_json(&url, true).await?;
        if let Some(first) = data
            .get("results")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        {
            return Ok(first.clone());
        }
        Ok(Value::Null)
    }

    async fn fetch_epub_json(&self, book_id: &str) -> LyraBooksResult<Value> {
        let urn = book_urn(book_id);
        let url = format!("{API_V2}/epubs/{urn}/");
        self.http.get_json(&url, true).await
    }

    async fn fetch_epub_file(&self, book_id: &str, relative_path: &str) -> LyraBooksResult<String> {
        let urn = book_urn(book_id);
        let url = format!("{API_V2}/epubs/{urn}/files/{relative_path}");
        self.http.get_text(&url, true).await
    }

    async fn extract_epub_html_metadata(
        &self,
        book_id: &str,
    ) -> LyraBooksResult<(Vec<String>, Vec<String>, Option<String>)> {
        let (title_res, copyright_res, cover_res) = tokio::join!(
            self.fetch_epub_file(book_id, "titlepage01.html"),
            self.fetch_epub_file(book_id, "copyright-page01.html"),
            self.fetch_epub_file(book_id, "cover.html"),
        );

        let title_html = unwrap_optional_html(title_res, "titlepage01.html")?;
        let copyright_html = unwrap_optional_html(copyright_res, "copyright-page01.html")?;
        let cover_html = unwrap_optional_html(cover_res, "cover.html")?;

        let authors = parse_authors_from_titlepage(&title_html);
        let publishers = parse_publishers_from_copyright(&copyright_html);
        let cover_url = parse_cover_from_html(&cover_html, self.http.base_url());

        Ok((authors, publishers, cover_url))
    }
}

fn unwrap_optional_html(res: LyraBooksResult<String>, label: &str) -> LyraBooksResult<String> {
    match res {
        Ok(html) => Ok(html),
        Err(err) if is_auth_or_block_error(&err) => Err(err),
        Err(err) => {
            tracing::debug!(page = label, error = %err, "Optional metadata HTML page unavailable");
            Ok(String::new())
        }
    }
}

pub(crate) fn is_auth_or_block_error(err: &LyraBooksError) -> bool {
    matches!(
        err.code,
        ErrorCode::AuthRequired
            | ErrorCode::SessionRejected
            | ErrorCode::UpstreamBlocked
            | ErrorCode::DownloadCancelled
    )
}

pub(crate) fn map_service_error(err: LyraBooksError, fallback: ErrorCode) -> LyraBooksError {
    if is_auth_or_block_error(&err)
        || matches!(
            err.code,
            ErrorCode::NetworkError
                | ErrorCode::Timeout
                | ErrorCode::InvalidBookId
                | ErrorCode::BookIdRequired
                | ErrorCode::BadRequest
        )
    {
        return err;
    }
    LyraBooksError::new(fallback, err.message)
}

fn parse_authors_from_titlepage(html: &str) -> Vec<String> {
    if html.is_empty() {
        return Vec::new();
    }
    let doc = Html::parse_document(html);
    let Ok(sel) = Selector::parse("p.author") else {
        return Vec::new();
    };
    let mut authors = Vec::new();
    for el in doc.select(&sel) {
        let raw: String = el.text().collect();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        for chunk in AUTHOR_Y_RE.split(trimmed) {
            for sub in chunk.split(',') {
                let s = sub.trim();
                if !s.is_empty() {
                    authors.push(s.to_owned());
                }
            }
        }
    }
    authors
}

fn parse_publishers_from_copyright(html: &str) -> Vec<String> {
    if html.is_empty() {
        return Vec::new();
    }
    let doc = Html::parse_document(html);
    let Ok(sel) = Selector::parse("span.publishername") else {
        return Vec::new();
    };
    let mut last_pub: Option<String> = None;
    for el in doc.select(&sel) {
        let raw: String = el.text().collect();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            last_pub = Some(trimmed.to_owned());
        }
    }
    last_pub.into_iter().collect()
}

fn parse_cover_from_html(html: &str, base_url: &str) -> Option<String> {
    if html.is_empty() {
        return None;
    }
    let doc = Html::parse_document(html);
    let sel = Selector::parse("img").ok()?;
    for el in doc.select(&sel) {
        if let Some(src) = el
            .value()
            .attr("src")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if src.starts_with("http://") || src.starts_with("https://") {
                return Some(src.to_owned());
            }
            let base = base_url.trim_end_matches('/');
            let path = if src.starts_with('/') {
                src.to_owned()
            } else {
                format!("/{src}")
            };
            return Some(format!("{base}{path}"));
        }
    }
    None
}

fn string_list_field(val: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(arr)) = val else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            item.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    item.get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
        })
        .collect()
}

fn string_or_list_field(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::Array(_)) => string_list_field(val),
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_owned()],
        _ => Vec::new(),
    }
}

fn extract_description(epub_data: &Value) -> Option<String> {
    epub_data
        .get("descriptions")
        .and_then(|d| d.get("text/html"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            epub_data
                .get("description")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_url_upgrades_to_1200w() {
        assert_eq!(
            upgrade_cover_url("https://learning.oreilly.com/library/cover/9781098150624/"),
            "https://learning.oreilly.com/library/cover/9781098150624/1200w/"
        );
        assert_eq!(
            upgrade_cover_url("https://learning.oreilly.com/library/cover/9781098150624/300w/"),
            "https://learning.oreilly.com/library/cover/9781098150624/1200w/"
        );
        assert_eq!(
            upgrade_cover_url("https://learning.oreilly.com/covers/urn:orm:book:1234/400w"),
            "https://learning.oreilly.com/covers/urn:orm:book:1234/1200w/"
        );
        assert_eq!(
            upgrade_cover_url("https://cdn.oreillystatic.com/other/cover.jpg"),
            "https://cdn.oreillystatic.com/other/cover.jpg"
        );
    }

    #[test]
    fn html_fallback_extractors_work() {
        let title_html =
            r#"<html><body><p class="author">Alice Smith y Bob Jones, Carol Lee</p></body></html>"#;
        assert_eq!(
            parse_authors_from_titlepage(title_html),
            vec!["Alice Smith", "Bob Jones", "Carol Lee"]
        );

        let copyright_html = r#"<html><body><span class="publishername">Old</span><span class="publishername">O'Reilly Media</span></body></html>"#;
        assert_eq!(
            parse_publishers_from_copyright(copyright_html),
            vec!["O'Reilly Media"]
        );

        let cover_html = r#"<html><body><img alt="cover" src="/library/cover/9781098150624/200w/"/></body></html>"#;
        assert_eq!(
            parse_cover_from_html(cover_html, "https://learning.oreilly.com").as_deref(),
            Some("https://learning.oreilly.com/library/cover/9781098150624/200w/")
        );
    }
}
