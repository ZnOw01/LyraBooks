//! O'Reilly V2 chapter pagination, TOC parsing, and reading-order reordering.

use crate::book::{book_urn, is_auth_or_block_error, map_service_error};
use crate::http_client::OreillyHttpClient;
use lyrabooks_core::{
    API_V2, BookMetadata, ChapterInfo, ErrorCode, LyraBooksResult, TocNode, validate_book_id,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const FRONT_MATTER_KEYWORDS: &[&str] = &[
    "cover",
    "halftitle",
    "titlepage",
    "title-page",
    "contents",
    "toc",
];

/// Extract the chapter filename from an O'Reilly `reference_id` by splitting on `"-/"`.
#[must_use]
pub fn extract_filename(reference_id: &str) -> String {
    match reference_id.split_once("-/") {
        Some((_, suffix)) => suffix.to_owned(),
        None => reference_id.to_owned(),
    }
}

/// Service for fetching and TOC-ordering book chapters.
#[derive(Debug, Clone)]
pub struct ChaptersService {
    http: Arc<OreillyHttpClient>,
}

impl ChaptersService {
    #[must_use]
    pub fn new(http: Arc<OreillyHttpClient>) -> Self {
        Self { http }
    }

    /// Fetch the full chapter list (paginated via `next` with cycle guard) and reorder by TOC.
    pub async fn fetch_chapters(
        &self,
        book_id: &str,
        metadata: Option<&BookMetadata>,
    ) -> LyraBooksResult<Vec<ChapterInfo>> {
        let validated_id = validate_book_id(book_id)?;
        let chapters_url = metadata.and_then(|m| m.chapters_url.as_deref());
        let toc_url = metadata.and_then(|m| m.table_of_contents_url.as_deref());

        let (chapters_res, toc_res) = tokio::join!(
            self.fetch_list(&validated_id, chapters_url),
            self.fetch_toc(&validated_id, toc_url)
        );

        let chapters = chapters_res?;
        let toc = match toc_res {
            Ok(nodes) => nodes,
            Err(err) if is_auth_or_block_error(&err) => return Err(err),
            Err(err) => {
                tracing::debug!(error = %err, "TOC unavailable; preserving raw chapter order");
                Vec::new()
            }
        };

        Ok(Self::reorder_by_toc(chapters, &toc))
    }

    /// Fetch paginated chapter metadata from `/api/v2/epub-chapters/?epub_identifier=...`.
    pub async fn fetch_list(
        &self,
        book_id: &str,
        chapters_url: Option<&str>,
    ) -> LyraBooksResult<Vec<ChapterInfo>> {
        let validated_id = validate_book_id(book_id)?;
        let initial = chapters_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{API_V2}/epub-chapters/?epub_identifier={}",
                    book_urn(&validated_id)
                )
            });

        let mut next_url = Some(initial);
        let mut seen_urls: HashSet<String> = HashSet::new();
        let mut chapters = Vec::new();

        while let Some(raw_url) = next_url {
            let resolved = self.http.resolve_url(&raw_url)?;
            if !seen_urls.insert(resolved) {
                tracing::warn!("Detected chapter pagination cycle; stopping pagination");
                break;
            }

            let data: Value = self
                .http
                .get_json(&raw_url, true)
                .await
                .map_err(|e| map_service_error(e, ErrorCode::BookChaptersFailed))?;

            if let Some(items) = data.get("results").and_then(Value::as_array) {
                for ch in items {
                    let reference_id = ch
                        .get("reference_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let related = ch.get("related_assets");
                    chapters.push(ChapterInfo {
                        ourn: ch
                            .get("ourn")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        title: ch
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        filename: extract_filename(reference_id),
                        content_url: ch
                            .get("content_url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        images: json_string_vec(related.and_then(|r| r.get("images"))),
                        stylesheets: json_string_vec(related.and_then(|r| r.get("stylesheets"))),
                        virtual_pages: ch
                            .get("virtual_pages")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok()),
                        minutes_required: ch.get("minutes_required").and_then(Value::as_f64),
                    });
                }
            }

            next_url = data
                .get("next")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }

        Ok(chapters)
    }

    /// Fetch and parse Table of Contents tree (accepts `[...]` or `{"results": [...]}`).
    pub async fn fetch_toc(
        &self,
        book_id: &str,
        toc_url: Option<&str>,
    ) -> LyraBooksResult<Vec<TocNode>> {
        let validated_id = validate_book_id(book_id)?;
        let url = toc_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{API_V2}/epubs/{}/table-of-contents/",
                    book_urn(&validated_id)
                )
            });

        let data: Value = self
            .http
            .get_json(&url, true)
            .await
            .map_err(|e| map_service_error(e, ErrorCode::BookChaptersFailed))?;

        Ok(parse_toc_value(&data))
    }

    /// Reorder `chapters` to match TOC DFS order, keeping unmatched front-matter first
    /// and unmatched back-matter last.
    #[must_use]
    pub fn reorder_by_toc(chapters: Vec<ChapterInfo>, toc: &[TocNode]) -> Vec<ChapterInfo> {
        let ordered_filenames = flatten_toc_filenames(toc);
        if ordered_filenames.is_empty() {
            return chapters;
        }

        let original_filenames: Vec<String> = chapters.iter().map(|c| c.filename.clone()).collect();
        let mut chapter_map: HashMap<String, ChapterInfo> = chapters
            .into_iter()
            .map(|ch| (ch.filename.clone(), ch))
            .collect();

        let mut ordered = Vec::with_capacity(chapter_map.len());
        for filename in ordered_filenames {
            if let Some(ch) = chapter_map.remove(&filename) {
                ordered.push(ch);
            }
        }

        let mut front = Vec::new();
        let mut back = Vec::new();
        for fname in original_filenames {
            if let Some(ch) = chapter_map.remove(&fname) {
                if is_front_matter(&ch) {
                    front.push(ch);
                } else {
                    back.push(ch);
                }
            }
        }

        let mut final_list = Vec::with_capacity(front.len() + ordered.len() + back.len());
        final_list.extend(front);
        final_list.extend(ordered);
        final_list.extend(back);
        final_list
    }

    /// Download raw chapter HTML/XHTML content from `content_url`.
    pub async fn fetch_content(&self, content_url: &str) -> LyraBooksResult<String> {
        self.http.get_text(content_url, true).await
    }
}

fn is_front_matter(ch: &ChapterInfo) -> bool {
    let fname_lower = ch.filename.to_ascii_lowercase();
    let title_lower = ch.title.to_ascii_lowercase();
    FRONT_MATTER_KEYWORDS
        .iter()
        .any(|kw| fname_lower.contains(kw) || title_lower.contains(kw))
}

fn flatten_toc_filenames(toc: &[TocNode]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    walk_toc(toc, &mut out, &mut seen);
    out
}

fn walk_toc(nodes: &[TocNode], out: &mut Vec<String>, seen: &mut HashSet<String>) {
    for node in nodes {
        if let Some(reference) = node
            .reference_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .or(node.href.as_deref())
        {
            let fname = extract_filename(reference.split(['#', '?']).next().unwrap_or_default());
            if !fname.is_empty() && seen.insert(fname.clone()) {
                out.push(fname);
            }
        }
        if !node.children.is_empty() {
            walk_toc(&node.children, out, seen);
        }
    }
}

fn parse_toc_value(val: &Value) -> Vec<TocNode> {
    let items = match val {
        Value::Array(arr) => arr,
        Value::Object(map) => match map.get("results").and_then(Value::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    items.iter().filter_map(parse_toc_node).collect()
}

fn parse_toc_node(val: &Value) -> Option<TocNode> {
    let obj = val.as_object()?;
    let reference_id = obj
        .get("reference_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let title = obj
        .get("title")
        .or_else(|| obj.get("label"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let href = obj
        .get("href")
        .or_else(|| obj.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let children = obj
        .get("children")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_toc_node).collect())
        .unwrap_or_default();

    Some(TocNode {
        reference_id,
        title,
        href,
        children,
    })
}

fn json_string_vec(val: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(arr)) = val else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_chapter(filename: &str, title: &str) -> ChapterInfo {
        ChapterInfo {
            ourn: format!("urn:orm:chapter:{filename}"),
            title: title.to_owned(),
            filename: filename.to_owned(),
            content_url: format!("https://learning.oreilly.com/files/{filename}"),
            images: Vec::new(),
            stylesheets: Vec::new(),
            virtual_pages: None,
            minutes_required: None,
        }
    }

    #[test]
    fn extract_filename_splits_on_dash_slash() {
        assert_eq!(
            extract_filename("9781098150624-/OEBPS/ch01.xhtml"),
            "OEBPS/ch01.xhtml"
        );
        assert_eq!(extract_filename("ch02.html"), "ch02.html");
    }

    #[test]
    fn reorder_by_toc_places_front_then_dfs_then_back() {
        let chapters = vec![
            mk_chapter("appendix.html", "Appendix"),
            mk_chapter("ch02.html", "Chapter 2"),
            mk_chapter("cover.html", "Cover"),
            mk_chapter("ch01.html", "Chapter 1"),
            mk_chapter("titlepage.html", "Title Page"),
        ];

        let toc = vec![
            TocNode {
                reference_id: Some("9781098150624-/ch01.html".into()),
                title: "Chapter 1".into(),
                href: None,
                children: vec![TocNode {
                    reference_id: Some("9781098150624-/ch01.html".into()), // duplicate
                    title: "Section 1.1".into(),
                    href: None,
                    children: vec![],
                }],
            },
            TocNode {
                reference_id: Some("9781098150624-/ch02.html".into()),
                title: "Chapter 2".into(),
                href: None,
                children: vec![],
            },
        ];

        let reordered = ChaptersService::reorder_by_toc(chapters, &toc);
        let names: Vec<&str> = reordered.iter().map(|c| c.filename.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "cover.html",
                "titlepage.html",
                "ch01.html",
                "ch02.html",
                "appendix.html"
            ]
        );
    }

    #[test]
    fn parse_toc_supports_array_and_results_object() {
        let arr_json = serde_json::json!([
            {"reference_id": "id-/ch01.html", "title": "Ch 1", "children": []}
        ]);
        assert_eq!(parse_toc_value(&arr_json).len(), 1);

        let obj_json = serde_json::json!({
            "results": [
                {"reference_id": "id-/ch01.html", "title": "Ch 1", "children": []}
            ]
        });
        assert_eq!(parse_toc_value(&obj_json).len(), 1);
    }

    #[test]
    fn toc_uses_file_part_only_and_accepts_href_only_entries() {
        let chapters = vec![
            mk_chapter("b.html", "B"),
            mk_chapter("c.html", "C"),
            mk_chapter("a.html", "A"),
        ];
        let toc = parse_toc_value(&serde_json::json!([
            {"reference_id":"id-/a.html#heading"},
            {"href":"c.html?edition=2#intro"},
            {"reference_id":"id-/b.html"}
        ]));
        let ordered = ChaptersService::reorder_by_toc(chapters, &toc);
        assert_eq!(
            ordered
                .iter()
                .map(|ch| ch.filename.as_str())
                .collect::<Vec<_>>(),
            ["a.html", "c.html", "b.html"]
        );
    }
}
