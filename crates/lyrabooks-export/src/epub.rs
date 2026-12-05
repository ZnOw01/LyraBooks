//! EPUB 3 package generator (`mimetype`, `META-INF/container.xml`, `OEBPS/content.opf`,
//! `toc.ncx`, `nav.xhtml`, global internal `#fragment` resolution, and ZIP assembly).

use crate::html_processor::{VOID_TAGS, book_language, escape_xml_attr, escape_xml_text};
use crate::paths::{
    resolve_contained_path, resolve_existing_contained_file, validate_single_filename,
};
use chrono::Utc;
use lyrabooks_core::{
    BookMetadata, ChapterInfo, ErrorCode, LyraBooksError, LyraBooksResult, TocNode,
    sanitize_filename,
};
use regex::Regex;
use scraper::Html;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static XML_ID_INVALID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_.\-]").expect("valid regex"));

static ID_ATTR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bid="([^"]+)""#).expect("valid regex"));

static NAME_ATTR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bname="([^"]+)""#).expect("valid regex"));

static HREF_OR_SRC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\b(href|src)="([^"]*)""#).expect("valid regex"));

static SCHEME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.\-]*:").expect("valid regex"));

/// Generates EPUB 3 archives from downloaded O'Reilly book metadata, chapters, TOC, and assets.
#[derive(Debug, Default, Clone, Copy)]
pub struct EpubGenerator;

impl EpubGenerator {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Generate `<book_dir>/<sanitized_title>.epub` from `OEBPS/` contents.
    ///
    /// Leaves `mimetype`, `META-INF/`, and `OEBPS/` intact so `PdfGenerator` can render
    /// against `OEBPS/` afterwards; call [`Self::cleanup_intermediate`] once all export
    /// formats have completed.
    pub fn generate(
        &self,
        book: &BookMetadata,
        chapters: &[ChapterInfo],
        toc: &[TocNode],
        book_dir: &Path,
        css_files: &[String],
        cover_image: Option<&str>,
    ) -> LyraBooksResult<PathBuf> {
        let oebps_dir = book_dir.join("OEBPS");
        let meta_inf_dir = book_dir.join("META-INF");
        fs::create_dir_all(&oebps_dir)?;
        fs::create_dir_all(&meta_inf_dir)?;

        let canonical_book_dir = fs::canonicalize(book_dir)?;
        let oebps = resolve_contained_path(&canonical_book_dir, "OEBPS")?;
        let meta_inf = resolve_contained_path(&canonical_book_dir, "META-INF")?;

        // Validate all chapter paths stay strictly confined inside OEBPS
        let chapter_rel_paths = normalize_and_validate_chapters(&oebps, chapters)?;

        // Write mimetype + container.xml
        write_mimetype(&canonical_book_dir)?;
        write_container_xml(&meta_inf)?;

        // Effective TOC (fallback to chapters when TOC is empty so nav.xhtml <ol> stays valid)
        let fallback_toc;
        let effective_toc: &[TocNode] = if toc.is_empty() && !chapters.is_empty() {
            fallback_toc = chapters
                .iter()
                .map(|ch| TocNode {
                    reference_id: None,
                    title: ch.title.clone(),
                    href: Some(chapter_xhtml_rel(&ch.filename)),
                    children: Vec::new(),
                })
                .collect::<Vec<_>>();
            &fallback_toc
        } else {
            toc
        };

        write_content_opf(
            &oebps,
            book,
            chapters,
            &chapter_rel_paths,
            css_files,
            cover_image,
        )?;
        write_toc_ncx(&oebps, book, effective_toc)?;
        write_nav_xhtml(&oebps, book, effective_toc)?;

        // Resolve all internal cross-chapter #fragment references
        self.resolve_internal_links(&oebps)?;

        // Validate every manifest chapter file exists inside OEBPS
        validate_manifest_files(&oebps, &chapter_rel_paths)?;

        // Package ZIP archive
        let title_for_name = if book.title.trim().is_empty() {
            book.id.as_str()
        } else {
            book.title.as_str()
        };
        let epub_name = sanitize_filename(title_for_name);
        validate_single_filename(&epub_name)?;
        let epub_path = canonical_book_dir.join(format!("{epub_name}.epub"));
        create_epub_zip(&canonical_book_dir, &epub_path)?;

        Ok(epub_path)
    }

    /// Scan all `OEBPS/**/*.xhtml` for `id="..."` / `name="..."` attributes and rewrite
    /// every `href`/`src` containing `#fragment` across `*.xhtml` and `toc.ncx` to the
    /// exact owning file (stripping dangling fragments that exist nowhere).
    pub fn resolve_internal_links(&self, oebps: &Path) -> LyraBooksResult<()> {
        let canonical_oebps = fs::canonicalize(oebps)?;
        let xhtml_files = collect_files_with_ext(&canonical_oebps, "xhtml")?;

        let mut id_map: HashMap<String, String> = HashMap::new();
        for xhtml in &xhtml_files {
            let rel_path = to_posix_rel(&canonical_oebps, xhtml)?;
            let text = fs::read_to_string(xhtml)?;
            for caps in ID_ATTR_RE.captures_iter(&text) {
                id_map.insert(caps[1].to_owned(), rel_path.clone());
            }
            for caps in NAME_ATTR_RE.captures_iter(&text) {
                id_map
                    .entry(caps[1].to_owned())
                    .or_insert_with(|| rel_path.clone());
            }
        }

        if !id_map.is_empty() {
            let mut documents = xhtml_files.clone();
            let toc_ncx = canonical_oebps.join("toc.ncx");
            if toc_ncx.is_file() {
                documents.push(toc_ncx);
            }

            for doc_path in documents {
                let rel_doc = to_posix_rel(&canonical_oebps, &doc_path)?;
                let doc_dir = posix_dirname(&rel_doc);
                let text = fs::read_to_string(&doc_path)?;

                let rewritten = HREF_OR_SRC_RE.replace_all(&text, |caps: &regex::Captures<'_>| {
                    let attr = &caps[1];
                    let val = &caps[2];
                    let Some((file_part, frag)) = val.split_once('#') else {
                        return caps[0].to_owned();
                    };
                    if is_external_url(file_part) {
                        return caps[0].to_owned();
                    }

                    match id_map.get(frag) {
                        None => {
                            if file_part.is_empty() {
                                format!("{attr}=\"\"")
                            } else {
                                format!("{attr}=\"{file_part}\"")
                            }
                        }
                        Some(target) => {
                            let relative_target = posix_relpath(target, &doc_dir);
                            if file_part.is_empty() {
                                format!("{attr}=\"{relative_target}#{frag}\"")
                            } else {
                                let joined = posix_norm_join(&doc_dir, file_part);
                                if joined != *target {
                                    format!("{attr}=\"{relative_target}#{frag}\"")
                                } else {
                                    caps[0].to_owned()
                                }
                            }
                        }
                    }
                });

                if rewritten.as_ref() != text {
                    fs::write(&doc_path, rewritten.as_ref())?;
                }
            }
        }

        // Repair any malformed `/ />` void tags left by earlier steps
        for xhtml in xhtml_files {
            let text = fs::read_to_string(&xhtml)?;
            let mut fixed = text.clone();
            for tag in VOID_TAGS {
                let pattern = format!(r"(?i)<{tag}\b([^>]*?)\s*/\s*/>");
                let re = Regex::new(&pattern).expect("valid void tag regex");
                fixed = re.replace_all(&fixed, format!("<{tag}$1 />")).into_owned();
            }
            if fixed != text {
                fs::write(&xhtml, fixed)?;
            }
        }

        Ok(())
    }

    /// Remove intermediate `mimetype`, `META-INF/`, and `OEBPS/` build artifacts under `book_dir`.
    /// Call this only *after* both EPUB and PDF generation have finished.
    pub fn cleanup_intermediate(&self, book_dir: &Path) -> LyraBooksResult<()> {
        if !book_dir.exists() {
            return Ok(());
        }
        let canonical_book = fs::canonicalize(book_dir)?;
        for name in ["mimetype", "META-INF", "OEBPS"] {
            let candidate = canonical_book.join(name);
            let Ok(meta) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let target = fs::canonicalize(&candidate).map_err(|_| {
                    LyraBooksError::new(
                        ErrorCode::PathOutsideOutputDir,
                        "Refusing to remove broken symlink during cleanup",
                    )
                })?;
                if !target.starts_with(&canonical_book) {
                    return Err(LyraBooksError::new(
                        ErrorCode::PathOutsideOutputDir,
                        "Refusing to follow symlink outside book directory during cleanup",
                    ));
                }
                fs::remove_file(&candidate)?;
            } else if meta.is_file() {
                fs::remove_file(&candidate)?;
            } else if meta.is_dir() {
                fs::remove_dir_all(&candidate)?;
            }
        }
        Ok(())
    }
}

fn chapter_xhtml_rel(filename: &str) -> String {
    let trimmed = filename.trim();
    if let Some(stem) = trimmed.strip_suffix(".html") {
        format!("{stem}.xhtml")
    } else if trimmed.contains(".html") {
        trimmed.replace(".html", ".xhtml")
    } else {
        trimmed.to_owned()
    }
}

fn normalize_and_validate_chapters(
    oebps: &Path,
    chapters: &[ChapterInfo],
) -> LyraBooksResult<Vec<String>> {
    let mut rel_paths = Vec::with_capacity(chapters.len());
    for ch in chapters {
        let rel = chapter_xhtml_rel(&ch.filename);
        let resolved = resolve_contained_path(oebps, &rel)?;
        let posix_rel = to_posix_rel(oebps, &resolved)?;
        rel_paths.push(posix_rel);
    }
    Ok(rel_paths)
}

fn write_mimetype(book_dir: &Path) -> LyraBooksResult<()> {
    let path = resolve_contained_path(book_dir, "mimetype")?;
    fs::write(path, b"application/epub+zip")?;
    Ok(())
}

fn write_container_xml(meta_inf: &Path) -> LyraBooksResult<()> {
    let content = "<?xml version=\"1.0\"?>\n\
<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\">\n\
  <rootfiles>\n\
    <rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/>\n\
  </rootfiles>\n\
</container>";
    fs::write(meta_inf.join("container.xml"), content)?;
    Ok(())
}

fn sanitize_xml_text(text: &str) -> String {
    text.replace(['\u{93}', '\u{94}'], "\"")
        .replace('\u{92}', "'")
        .replace(['\u{96}', '\u{97}'], "--")
        .chars()
        .filter(|&c| c == '\t' || c == '\n' || c == '\r' || (c as u32) >= 0x20)
        .collect()
}

fn plain_description(raw: Option<&str>, limit: usize) -> String {
    let Some(raw_html) = raw.filter(|s| !s.trim().is_empty()) else {
        return String::new();
    };
    let doc = Html::parse_fragment(raw_html);
    let collapsed = doc
        .root_element()
        .text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    let char_count = collapsed.chars().count();
    if char_count <= limit {
        return collapsed;
    }

    let prefix: String = collapsed.chars().take(limit).collect();
    let cut = match prefix.rfind(' ') {
        Some(idx) if idx > 0 => &prefix[..idx],
        _ => prefix.as_str(),
    };
    format!("{cut}…")
}

fn book_identifier(book: &BookMetadata) -> &str {
    if let Some(isbn) = book.isbn.as_deref().filter(|s| !s.trim().is_empty()) {
        isbn.trim()
    } else if !book.id.trim().is_empty() {
        book.id.trim()
    } else {
        "unknown"
    }
}

fn sanitize_xml_id(raw: &str) -> String {
    let mut sanitized = XML_ID_INVALID_RE.replace_all(raw, "_").into_owned();
    if sanitized.starts_with(|c: char| c.is_ascii_digit()) {
        sanitized.insert(0, '_');
    }
    if sanitized.is_empty() {
        "_id".to_owned()
    } else {
        sanitized
    }
}

fn image_media_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

fn write_content_opf(
    oebps: &Path,
    book: &BookMetadata,
    _chapters: &[ChapterInfo],
    chapter_rel_paths: &[String],
    css_files: &[String],
    cover_image: Option<&str>,
) -> LyraBooksResult<()> {
    let title = escape_xml_text(&sanitize_xml_text(if book.title.trim().is_empty() {
        "Unknown"
    } else {
        book.title.as_str()
    }));
    let identifier = escape_xml_text(&sanitize_xml_text(book_identifier(book)));
    let description = escape_xml_text(&sanitize_xml_text(&plain_description(
        book.description.as_deref(),
        500,
    )));
    let language = book_language(Some(book.language.as_str()));

    let mut author_xml = String::new();
    for author in &book.authors {
        let clean = sanitize_xml_text(author);
        if !clean.trim().is_empty() {
            author_xml.push_str(&format!(
                "    <dc:creator>{}</dc:creator>\n",
                escape_xml_text(&clean)
            ));
        }
    }

    let mut publisher_xml = String::new();
    for pub_name in &book.publishers {
        let clean = sanitize_xml_text(pub_name);
        if !clean.trim().is_empty() {
            publisher_xml.push_str(&format!(
                "    <dc:publisher>{}</dc:publisher>\n",
                escape_xml_text(&clean)
            ));
        }
    }

    let mut manifest_items = vec![
        "    <item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/>".to_owned(),
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>".to_owned(),
    ];

    for (i, rel_path) in chapter_rel_paths.iter().enumerate() {
        manifest_items.push(format!(
            "    <item id=\"ch{i:03}\" href=\"{}\" media-type=\"application/xhtml+xml\"/>",
            escape_xml_attr(rel_path)
        ));
    }

    for (i, _css) in css_files.iter().enumerate() {
        manifest_items.push(format!(
            "    <item id=\"css{i:02}\" href=\"Styles/Style{i:02}.css\" media-type=\"text/css\"/>"
        ));
    }

    let images_dir = oebps.join("Images");
    let mut used_img_ids: HashSet<String> = HashSet::new();
    let mut cover_filename: Option<String> = None;

    if let Some(cover_name) = cover_image.filter(|s| !s.trim().is_empty()) {
        validate_single_filename(cover_name)?;
        if images_dir.is_dir()
            && let Ok(cover_path) = resolve_existing_contained_file(&images_dir, cover_name)
        {
            let stem = cover_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("cover");
            let img_id = sanitize_xml_id(&format!("img_{stem}"));
            used_img_ids.insert(img_id.clone());
            manifest_items.push(format!(
                "    <item id=\"{}\" href=\"Images/{}\" media-type=\"{}\" properties=\"cover-image\"/>",
                escape_xml_attr(&img_id),
                escape_xml_attr(cover_name),
                image_media_type(&cover_path)
            ));
            cover_filename = Some(cover_name.to_owned());
        }
    }

    if images_dir.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(&images_dir)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        entries.sort();

        for img_path in entries {
            let Some(file_name) = img_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if cover_filename.as_deref() == Some(file_name) {
                continue;
            }
            let stem = img_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("asset");
            let ext = img_path.extension().and_then(|s| s.to_str()).unwrap_or("");
            let mut img_id = sanitize_xml_id(&format!("img_{stem}"));
            if used_img_ids.contains(&img_id) {
                let with_ext = if ext.is_empty() {
                    format!("{img_id}_1")
                } else {
                    sanitize_xml_id(&format!("{img_id}_{ext}"))
                };
                img_id = with_ext;
            }
            let mut counter = 2usize;
            while used_img_ids.contains(&img_id) {
                img_id = sanitize_xml_id(&format!("img_{stem}_{counter}"));
                counter += 1;
            }
            used_img_ids.insert(img_id.clone());
            manifest_items.push(format!(
                "    <item id=\"{}\" href=\"Images/{}\" media-type=\"{}\"/>",
                escape_xml_attr(&img_id),
                escape_xml_attr(file_name),
                image_media_type(&img_path)
            ));
        }
    }

    let spine_items: Vec<String> = (0..chapter_rel_paths.len())
        .map(|i| format!("    <itemref idref=\"ch{i:03}\"/>"))
        .collect();

    let description_xml = if description.is_empty() {
        String::new()
    } else {
        format!("    <dc:description>{description}</dc:description>\n")
    };
    let date_xml = book
        .publication_date
        .as_deref()
        .map(sanitize_xml_text)
        .filter(|d| !d.trim().is_empty())
        .map(|d| format!("    <dc:date>{}</dc:date>\n", escape_xml_text(d.trim())))
        .unwrap_or_default();

    let modified_timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<package xmlns=\"http://www.idpf.org/2007/opf\" unique-identifier=\"bookid\" version=\"3.0\">\n\
  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\">\n\
    <dc:title>{title}</dc:title>\n\
{author_xml}{publisher_xml}{description_xml}    <dc:language>{language}</dc:language>\n\
    <dc:identifier id=\"bookid\">{identifier}</dc:identifier>\n\
{date_xml}    <meta property=\"dcterms:modified\">{modified_timestamp}</meta>\n\
  </metadata>\n\
  <manifest>\n\
{}\n\
  </manifest>\n\
  <spine toc=\"ncx\">\n\
{}\n\
  </spine>\n\
</package>",
        manifest_items.join("\n"),
        spine_items.join("\n")
    );

    fs::write(oebps.join("content.opf"), opf)?;
    Ok(())
}

fn write_toc_ncx(oebps: &Path, book: &BookMetadata, toc: &[TocNode]) -> LyraBooksResult<()> {
    let title = escape_xml_text(&sanitize_xml_text(if book.title.trim().is_empty() {
        "Unknown"
    } else {
        book.title.as_str()
    }));
    let uid = escape_xml_attr(&sanitize_xml_text(book_identifier(book)));
    let authors = if book.authors.is_empty() {
        "Unknown".to_owned()
    } else {
        book.authors.join(", ")
    };
    let authors_escaped = escape_xml_text(&sanitize_xml_text(&authors));

    let max_depth = get_max_depth(toc, 1);
    let mut play_order = 1usize;
    let mut used_ids = HashSet::new();
    let nav_points = build_nav_points(toc, &mut play_order, 4, &mut used_ids);

    let ncx = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\" standalone=\"no\"?>\n\
<!DOCTYPE ncx PUBLIC \"-//NISO//DTD ncx 2005-1//EN\" \"http://www.daisy.org/z3986/2005/ncx-2005-1.dtd\">\n\
<ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\">\n\
  <head>\n\
    <meta content=\"{uid}\" name=\"dtb:uid\"/>\n\
    <meta content=\"{max_depth}\" name=\"dtb:depth\"/>\n\
    <meta content=\"0\" name=\"dtb:totalPageCount\"/>\n\
    <meta content=\"0\" name=\"dtb:maxPageNumber\"/>\n\
  </head>\n\
  <docTitle>\n\
    <text>{title}</text>\n\
  </docTitle>\n\
  <docAuthor>\n\
    <text>{authors_escaped}</text>\n\
  </docAuthor>\n\
  <navMap>\n\
{nav_points}\n\
  </navMap>\n\
</ncx>"
    );

    fs::write(oebps.join("toc.ncx"), ncx)?;
    Ok(())
}

fn write_nav_xhtml(oebps: &Path, book: &BookMetadata, toc: &[TocNode]) -> LyraBooksResult<()> {
    let title = escape_xml_text(&sanitize_xml_text(if book.title.trim().is_empty() {
        "Unknown"
    } else {
        book.title.as_str()
    }));
    let lang = book_language(Some(book.language.as_str()));
    let nav_items = build_nav_ol(toc, 6);

    let nav = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<!DOCTYPE html>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{lang}\" xml:lang=\"{lang}\">\n\
<head>\n\
  <title>{title}</title>\n\
</head>\n\
<body>\n\
  <nav epub:type=\"toc\" id=\"toc\">\n\
    <h1>Table of Contents</h1>\n\
    <ol>\n\
{nav_items}\n\
    </ol>\n\
  </nav>\n\
</body>\n\
</html>"
    );

    fs::write(oebps.join("nav.xhtml"), nav)?;
    Ok(())
}

fn toc_item_href(item: &TocNode) -> String {
    let raw = if let Some(href) = item.href.as_deref().filter(|s| !s.trim().is_empty()) {
        href.trim()
    } else if let Some(ref_id) = item.reference_id.as_deref() {
        ref_id.rsplit("-/").next().unwrap_or(ref_id).trim()
    } else {
        ""
    };

    if raw.is_empty() {
        return String::new();
    }

    let (before_frag, frag) = match raw.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (raw, None),
    };
    let (path_part, query) = match before_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_frag, None),
    };
    let mut rebuilt = path_part.replace(".html", ".xhtml");
    if let Some(q) = query {
        rebuilt.push('?');
        rebuilt.push_str(q);
    }
    if let Some(f) = frag {
        rebuilt.push('#');
        rebuilt.push_str(f);
    }
    rebuilt
}

fn build_nav_points(
    items: &[TocNode],
    play_order: &mut usize,
    indent: usize,
    used_ids: &mut HashSet<String>,
) -> String {
    let mut lines = Vec::new();
    let spaces = " ".repeat(indent);

    for item in items {
        let href = toc_item_href(item);
        let raw_id = href
            .split_once('#')
            .map(|(_, f)| f)
            .filter(|f| !f.is_empty())
            .or_else(|| {
                item.reference_id
                    .as_deref()
                    .and_then(|r| r.rsplit(':').next())
            })
            .unwrap_or("navpoint");
        let base_id = sanitize_xml_id(&raw_id.replace(".html", "").replace(".xhtml", ""));
        let mut nav_id = base_id.clone();
        if !used_ids.insert(nav_id.clone()) {
            nav_id = format!("{base_id}_{}", *play_order);
            used_ids.insert(nav_id.clone());
        }

        let current_order = *play_order;
        *play_order += 1;

        let label = escape_xml_text(&sanitize_xml_text(&item.title));
        lines.push(format!(
            "{spaces}<navPoint id=\"{}\" playOrder=\"{current_order}\">",
            escape_xml_attr(&nav_id)
        ));
        lines.push(format!(
            "{spaces}  <navLabel><text>{label}</text></navLabel>"
        ));
        lines.push(format!(
            "{spaces}  <content src=\"{}\"/>",
            escape_xml_attr(&href)
        ));

        if !item.children.is_empty() {
            lines.push(build_nav_points(
                &item.children,
                play_order,
                indent + 2,
                used_ids,
            ));
        }

        lines.push(format!("{spaces}</navPoint>"));
    }

    lines.join("\n")
}

fn build_nav_ol(items: &[TocNode], indent: usize) -> String {
    let mut lines = Vec::new();
    let spaces = " ".repeat(indent);

    for item in items {
        let label = escape_xml_text(&sanitize_xml_text(&item.title));
        let href = toc_item_href(item);

        if item.children.is_empty() {
            lines.push(format!(
                "{spaces}<li><a href=\"{}\">{label}</a></li>",
                escape_xml_attr(&href)
            ));
        } else {
            lines.push(format!("{spaces}<li>"));
            lines.push(format!(
                "{spaces}  <a href=\"{}\">{label}</a>",
                escape_xml_attr(&href)
            ));
            lines.push(format!("{spaces}  <ol>"));
            lines.push(build_nav_ol(&item.children, indent + 4));
            lines.push(format!("{spaces}  </ol>"));
            lines.push(format!("{spaces}</li>"));
        }
    }

    lines.join("\n")
}

fn get_max_depth(items: &[TocNode], current: usize) -> usize {
    if items.is_empty() {
        return current;
    }
    let mut max_d = current;
    for item in items {
        if !item.children.is_empty() {
            max_d = max_d.max(get_max_depth(&item.children, current + 1));
        }
    }
    max_d
}

fn validate_manifest_files(oebps: &Path, chapter_rel_paths: &[String]) -> LyraBooksResult<()> {
    let mut missing = Vec::new();
    for rel in chapter_rel_paths {
        if resolve_existing_contained_file(oebps, rel).is_err() {
            missing.push(rel.clone());
        }
    }
    if !missing.is_empty() {
        let preview = missing
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let remaining = missing.len().saturating_sub(6);
        let suffix = if remaining > 0 {
            format!(" and {remaining} more")
        } else {
            String::new()
        };
        return Err(LyraBooksError::new(
            ErrorCode::DownloadFailed,
            format!("EPUB build is missing chapter files: {preview}{suffix}"),
        ));
    }
    Ok(())
}

fn create_epub_zip(book_dir: &Path, epub_path: &Path) -> LyraBooksResult<()> {
    let out_file = File::create(epub_path)?;
    let mut zip = ZipWriter::new(out_file);

    // 1. mimetype MUST be first and MUST use CompressionMethod::Stored
    let mimetype_path = resolve_existing_contained_file(book_dir, "mimetype")?;
    let mimetype_bytes = fs::read(&mimetype_path)?;
    let stored_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("mimetype", stored_opts).map_err(zip_err)?;
    zip.write_all(&mimetype_bytes)?;

    // 2. Collect META-INF/ and OEBPS/ files deterministically (excluding .pdf)
    let mut entries: BTreeMap<String, PathBuf> = BTreeMap::new();
    for subtree in ["META-INF", "OEBPS"] {
        let root = book_dir.join(subtree);
        if root.is_dir() {
            collect_zip_files(book_dir, &root, &mut entries)?;
        }
    }

    let deflated_opts =
        SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut buf = Vec::new();
    for (arcname, path) in entries {
        zip.start_file(arcname, deflated_opts).map_err(zip_err)?;
        buf.clear();
        File::open(&path)?.read_to_end(&mut buf)?;
        zip.write_all(&buf)?;
    }

    zip.finish().map_err(zip_err)?;
    Ok(())
}

fn collect_zip_files(
    book_dir: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, PathBuf>,
) -> LyraBooksResult<()> {
    let canonical_book = fs::canonicalize(book_dir)?;
    let mut children: Vec<_> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    children.sort();

    for path in children {
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&path).map_err(|_| {
                LyraBooksError::new(
                    ErrorCode::PathOutsideOutputDir,
                    "Broken symlink inside EPUB tree",
                )
            })?;
            if !resolved.starts_with(&canonical_book) {
                return Err(LyraBooksError::new(
                    ErrorCode::PathOutsideOutputDir,
                    "Symlink escapes book directory",
                ));
            }
        }
        if meta.is_dir() {
            collect_zip_files(book_dir, &path, out)?;
        } else if meta.is_file() {
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            {
                continue;
            }
            let arcname = to_posix_rel(&canonical_book, &fs::canonicalize(&path)?)?;
            out.insert(arcname, path);
        }
    }
    Ok(())
}

fn collect_files_with_ext(root: &Path, ext: &str) -> LyraBooksResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    collect_files_recursive(root, root, ext, &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_files_recursive(
    canonical_root: &Path,
    dir: &Path,
    ext: &str,
    out: &mut Vec<PathBuf>,
) -> LyraBooksResult<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&path).map_err(|_| {
                LyraBooksError::new(
                    ErrorCode::PathOutsideOutputDir,
                    "Broken symlink inside OEBPS",
                )
            })?;
            if !resolved.starts_with(canonical_root) {
                return Err(LyraBooksError::new(
                    ErrorCode::PathOutsideOutputDir,
                    "Symlink escapes OEBPS",
                ));
            }
        }
        if meta.is_dir() {
            collect_files_recursive(canonical_root, &path, ext, out)?;
        } else if meta.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn to_posix_rel(root: &Path, target: &Path) -> LyraBooksResult<String> {
    let rel = target.strip_prefix(root).map_err(|_| {
        LyraBooksError::new(
            ErrorCode::PathOutsideOutputDir,
            "Target path escapes root directory",
        )
    })?;
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    Ok(parts.join("/"))
}

fn is_external_url(url: &str) -> bool {
    url.starts_with("//") || SCHEME_RE.is_match(url)
}

fn posix_dirname(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_owned(),
        None => String::new(),
    }
}

fn posix_norm_join(base_dir: &str, rel: &str) -> String {
    let mut stack: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    stack.join("/")
}

fn posix_relpath(target: &str, start_dir: &str) -> String {
    let t_parts: Vec<&str> = target.split('/').filter(|s| !s.is_empty()).collect();
    let s_parts: Vec<&str> = start_dir.split('/').filter(|s| !s.is_empty()).collect();

    let mut common = 0usize;
    while common < t_parts.len() && common < s_parts.len() && t_parts[common] == s_parts[common] {
        common += 1;
    }

    let mut out = vec![".."; s_parts.len() - common];
    for &part in &t_parts[common..] {
        out.push(part);
    }

    if out.is_empty() {
        ".".to_owned()
    } else {
        out.join("/")
    }
}

fn zip_err(err: zip::result::ZipError) -> LyraBooksError {
    LyraBooksError::new(
        ErrorCode::DownloadFailed,
        format!("EPUB ZIP packaging failed: {err}"),
    )
}
