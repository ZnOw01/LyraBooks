//! Pure-Rust Typst PDF generator (`typst` + `typst-pdf` + `typst-assets`) with a hermetic
//! `TypstWorld` sandboxed strictly inside `book_dir/OEBPS`, full Typst syntax escaping, and
//! graceful missing/broken-image fallback.

use crate::html_processor::book_language;
use crate::paths::{
    resolve_contained_path, resolve_existing_contained_file, validate_single_filename,
};
use chrono::{Datelike, Local, Timelike, Utc};
use image::ImageFormat;
use lyrabooks_core::{
    BookMetadata, ChapterInfo, DownloadFormat, ErrorCode, LyraBooksError, LyraBooksResult, TocNode,
    sanitize_filename,
};
use scraper::node::{Element, Node};
use scraper::{ElementRef, Html, Selector};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use tracing::warn;
use typst::World;
use typst::diag::{FileError, FileResult, SourceDiagnostic};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst_pdf::PdfOptions;

static EMBEDDED_FONTS: LazyLock<(LazyHash<FontBook>, Vec<Font>)> = LazyLock::new(|| {
    let mut fonts = Vec::new();
    for raw in typst_assets::fonts() {
        fonts.extend(Font::iter(Bytes::new(raw)));
    }
    let book = LazyHash::new(FontBook::from_fonts(&fonts));
    (book, fonts)
});

static STANDARD_LIBRARY: LazyLock<LazyHash<typst::Library>> =
    LazyLock::new(|| LazyHash::new(<typst::Library as typst::LibraryExt>::default()));

/// Structured output returned by PDF generation across requested formats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PdfOutput {
    pub single_pdf: Option<PathBuf>,
    pub chapter_pdfs: Vec<PathBuf>,
}

/// Pure-Rust Typst PDF exporter supporting combined `"pdf"` and per-chapter `"pdf-chapters"`.
#[derive(Debug, Default, Clone, Copy)]
pub struct PdfGenerator;

impl PdfGenerator {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Generate PDF outputs for the requested formats (`Pdf` and/or `PdfChapters`).
    #[allow(clippy::too_many_arguments)]
    pub fn generate_for_formats(
        &self,
        formats: &[DownloadFormat],
        book: &BookMetadata,
        chapters: &[ChapterInfo],
        toc: &[TocNode],
        book_dir: &Path,
        css_files: &[String],
        cover_image: Option<&str>,
    ) -> LyraBooksResult<PdfOutput> {
        let mut output = PdfOutput::default();
        if formats.contains(&DownloadFormat::Pdf) {
            output.single_pdf =
                Some(self.generate(book, chapters, toc, book_dir, css_files, cover_image)?);
        }
        if formats.contains(&DownloadFormat::PdfChapters) {
            output.chapter_pdfs = self.generate_chapters(book, chapters, book_dir, css_files)?;
        }
        Ok(output)
    }

    /// Generate a single combined PDF (`<book_dir>/<sanitized_title>.pdf`) containing cover,
    /// clickable `#outline()` table of contents, PDF bookmarks, and all chapters.
    pub fn generate(
        &self,
        book: &BookMetadata,
        chapters: &[ChapterInfo],
        toc: &[TocNode],
        book_dir: &Path,
        _css_files: &[String],
        cover_image: Option<&str>,
    ) -> LyraBooksResult<PathBuf> {
        let oebps = resolve_contained_path(book_dir, "OEBPS")?;
        let canonical_book = fs::canonicalize(book_dir)?;

        let typst_src = build_combined_typst(book, chapters, toc, &oebps, cover_image)?;
        let pdf_bytes = compile_typst_to_pdf(&oebps, &typst_src)?;

        let title_for_name = if book.title.trim().is_empty() {
            "book"
        } else {
            book.title.as_str()
        };
        let safe_title = sanitize_filename(title_for_name);
        validate_single_filename(&safe_title)?;
        let pdf_path = canonical_book.join(format!("{safe_title}.pdf"));
        fs::write(&pdf_path, pdf_bytes)?;
        Ok(pdf_path)
    }

    /// Generate one PDF per chapter under `<book_dir>/PDF/{i+1:03}_{sanitized_chapter_title}.pdf`.
    pub fn generate_chapters(
        &self,
        book: &BookMetadata,
        chapters: &[ChapterInfo],
        book_dir: &Path,
        _css_files: &[String],
    ) -> LyraBooksResult<Vec<PathBuf>> {
        let oebps = resolve_contained_path(book_dir, "OEBPS")?;
        let canonical_book = fs::canonicalize(book_dir)?;
        let pdf_dir = canonical_book.join("PDF");
        fs::create_dir_all(&pdf_dir)?;

        let lang = book_language(Some(book.language.as_str()));
        let mut outputs = Vec::new();

        for (i, chapter) in chapters.iter().enumerate() {
            let rel_xhtml = chapter_xhtml_rel(&chapter.filename);
            let xhtml_path = match resolve_existing_contained_file(&oebps, &rel_xhtml) {
                Ok(p) => p,
                Err(err) if err.code == ErrorCode::PathNotFound => continue,
                Err(err) => return Err(err),
            };

            let raw_html = fs::read_to_string(&xhtml_path)?;
            let chapter_dir = xhtml_path.parent().unwrap_or(&oebps);
            let fallback_title = if chapter.title.trim().is_empty() {
                format!("Chapter {}", i + 1)
            } else {
                chapter.title.clone()
            };

            let typst_src = build_chapter_typst(
                &fallback_title,
                &book.authors,
                &lang,
                &raw_html,
                chapter_dir,
                &oebps,
            );
            let pdf_bytes = compile_typst_to_pdf(&oebps, &typst_src)?;

            let safe_title = sanitize_filename(&fallback_title);
            let filename = format!("{:03}_{safe_title}.pdf", i + 1);
            validate_single_filename(&filename)?;
            let out_path = pdf_dir.join(filename);
            fs::write(&out_path, pdf_bytes)?;
            outputs.push(out_path);
        }

        Ok(outputs)
    }
}

/// Inspect generated PDF bytes with `lopdf` and return the page count.
pub fn pdf_page_count(pdf_bytes: &[u8]) -> LyraBooksResult<usize> {
    let doc = lopdf::Document::load_mem(pdf_bytes).map_err(|e| {
        LyraBooksError::new(
            ErrorCode::DownloadFailed,
            format!("Generated PDF is unreadable by lopdf: {e}"),
        )
    })?;
    Ok(doc.get_pages().len())
}

/// Hermetic Typst `World` strictly confined to `oebps_root`.
///
/// Only embedded `typst-assets` fonts and validated regular files inside `oebps_root`
/// are accessible; any path traversal (`..`, NUL, leading `/`, symlinks escaping
/// `oebps_root`, or external Typst packages) fails closed with `FileError::AccessDenied`.
pub struct TypstWorld {
    oebps_root: PathBuf,
    main_id: FileId,
    main_source: Source,
    files: Mutex<HashMap<FileId, Bytes>>,
}

impl TypstWorld {
    pub fn new(oebps_root: &Path, main_markup: impl Into<String>) -> LyraBooksResult<Self> {
        let canonical_root = fs::canonicalize(oebps_root)?;
        if !canonical_root.is_dir() {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Typst world root OEBPS is not a directory",
            ));
        }
        let vpath = VirtualPath::new("main.typ").map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InternalError,
                format!("Invalid main vpath: {e:?}"),
            )
        })?;
        let main_id = RootedPath::new(VirtualRoot::Project, vpath).intern();
        let main_source = Source::new(main_id, main_markup.into());
        Ok(Self {
            oebps_root: canonical_root,
            main_id,
            main_source,
            files: Mutex::new(HashMap::new()),
        })
    }
}

impl World for TypstWorld {
    fn library(&self) -> &LazyHash<typst::Library> {
        &STANDARD_LIBRARY
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &EMBEDDED_FONTS.0
    }

    fn main(&self) -> FileId {
        self.main_id
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main_id {
            return Ok(self.main_source.clone());
        }
        Err(FileError::AccessDenied)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.main_id {
            return Ok(Bytes::from_string(self.main_source.text().to_owned()));
        }
        if !matches!(id.root(), VirtualRoot::Project) {
            return Err(FileError::AccessDenied);
        }

        if let Ok(cache) = self.files.lock()
            && let Some(cached) = cache.get(&id)
        {
            return Ok(cached.clone());
        }

        let rel = id.vpath().get_without_slash();
        let resolved = match resolve_existing_contained_file(&self.oebps_root, rel) {
            Ok(p) => p,
            Err(err) if err.code == ErrorCode::PathNotFound => {
                return Err(FileError::NotFound(PathBuf::from(rel)));
            }
            Err(_) => return Err(FileError::AccessDenied),
        };

        let raw = fs::read(&resolved).map_err(|e| FileError::from_io(e, Path::new(rel)))?;
        let bytes = Bytes::new(raw);
        if let Ok(mut cache) = self.files.lock() {
            cache.insert(id, bytes.clone());
        }
        Ok(bytes)
    }

    fn font(&self, index: usize) -> Option<Font> {
        EMBEDDED_FONTS.1.get(index).cloned()
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        match offset {
            None => {
                let now = Local::now();
                Datetime::from_ymd_hms(
                    now.year(),
                    now.month() as u8,
                    now.day() as u8,
                    now.hour() as u8,
                    now.minute() as u8,
                    now.second() as u8,
                )
            }
            Some(dur) => {
                let utc = Utc::now() + chrono::Duration::seconds(dur.seconds() as i64);
                Datetime::from_ymd_hms(
                    utc.year(),
                    utc.month() as u8,
                    utc.day() as u8,
                    utc.hour() as u8,
                    utc.minute() as u8,
                    utc.second() as u8,
                )
            }
        }
    }
}

fn compile_typst_to_pdf(oebps: &Path, typst_src: &str) -> LyraBooksResult<Vec<u8>> {
    let world = TypstWorld::new(oebps, typst_src)?;
    let warned = typst::compile(&world);
    for w in &warned.warnings {
        warn!("Typst warning: {}", w.message);
    }
    let document = warned.output.map_err(|errs| {
        LyraBooksError::new(
            ErrorCode::DownloadFailed,
            format!("Typst compilation failed: {}", format_diagnostics(&errs)),
        )
    })?;

    typst_pdf::pdf(&document, &PdfOptions::default()).map_err(|errs| {
        LyraBooksError::new(
            ErrorCode::DownloadFailed,
            format!("Typst PDF export failed: {}", format_diagnostics(&errs)),
        )
    })
}

fn format_diagnostics(diags: &[SourceDiagnostic]) -> String {
    diags
        .iter()
        .take(5)
        .map(|d| d.message.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

fn build_combined_typst(
    book: &BookMetadata,
    chapters: &[ChapterInfo],
    toc: &[TocNode],
    oebps: &Path,
    cover_image: Option<&str>,
) -> LyraBooksResult<String> {
    let lang = book_language(Some(book.language.as_str()));
    let title = if book.title.trim().is_empty() {
        "Untitled"
    } else {
        book.title.trim()
    };

    let mut out = String::with_capacity(16 * 1024);
    out.push_str(&typst_preamble(title, &book.authors, &lang, false));

    // Cover page (no page number footer)
    out.push_str("#page(footer: none)[\n");
    out.push_str("  #v(1.2in)\n");
    out.push_str("  #align(center)[\n");
    if let Some(cover_name) = cover_image.filter(|s| !s.trim().is_empty()) {
        let rel_cover = format!("Images/{cover_name}");
        if is_valid_typst_image(oebps, &rel_cover) {
            out.push_str(&format!(
                "    #image(\"{}\", width: auto, height: 4.8in, fit: \"contain\")\n",
                escape_typst_string(&format!("/{rel_cover}"))
            ));
            out.push_str("    #v(0.5in)\n");
        }
    }
    out.push_str(&format!(
        "    #text(size: 24pt, weight: \"bold\", fill: rgb(\"#333333\"))[{}]\n",
        escape_typst_text(title)
    ));
    if !book.authors.is_empty() {
        let authors_joined = book.authors.join(", ");
        out.push_str("    #v(0.3in)\n");
        out.push_str(&format!(
            "    #text(size: 14pt, fill: rgb(\"#555555\"))[{}]\n",
            escape_typst_text(&authors_joined)
        ));
    }
    if !book.publishers.is_empty() {
        let pubs_joined = book.publishers.join(", ");
        out.push_str("    #v(0.2in)\n");
        out.push_str(&format!(
            "    #text(size: 11pt, fill: rgb(\"#777777\"))[{}]\n",
            escape_typst_text(&pubs_joined)
        ));
    }
    out.push_str("  ]\n");
    out.push_str("]\n\n");

    // Table of Contents page (no page number footer; clickable #outline)
    if !toc.is_empty() || !chapters.is_empty() {
        out.push_str("#page(footer: none)[\n");
        out.push_str("  #outline(title: [Table of Contents], depth: 3, indent: 1.2em)\n");
        out.push_str("]\n\n");
    }

    // Chapters (page footer numbers enabled from here onward)
    let mut rendered_any = false;
    for (idx, chapter) in chapters.iter().enumerate() {
        let rel_xhtml = chapter_xhtml_rel(&chapter.filename);
        let xhtml_path = match resolve_existing_contained_file(oebps, &rel_xhtml) {
            Ok(p) => p,
            Err(err) if err.code == ErrorCode::PathNotFound => continue,
            Err(err) => return Err(err),
        };

        if rendered_any {
            out.push_str("#pagebreak(weak: true)\n\n");
        }
        rendered_any = true;

        let raw_html = fs::read_to_string(&xhtml_path)?;
        let chapter_dir = xhtml_path.parent().unwrap_or(oebps);
        let fallback_title = if chapter.title.trim().is_empty() {
            format!("Chapter {}", idx + 1)
        } else {
            chapter.title.clone()
        };

        let body_typst =
            render_chapter_html_to_typst(&raw_html, &fallback_title, chapter_dir, oebps);
        out.push_str(&body_typst);
        out.push('\n');
    }

    if !rendered_any {
        out.push_str(&format!("= {}\n", escape_typst_text(title)));
    }

    Ok(out)
}

fn build_chapter_typst(
    chapter_title: &str,
    authors: &[String],
    lang: &str,
    raw_html: &str,
    chapter_dir: &Path,
    oebps: &Path,
) -> String {
    let mut out = typst_preamble(chapter_title, authors, lang, true);
    out.push_str(&render_chapter_html_to_typst(
        raw_html,
        chapter_title,
        chapter_dir,
        oebps,
    ));
    out
}

fn typst_preamble(title: &str, authors: &[String], lang: &str, with_footer: bool) -> String {
    let author_tuple = if authors.is_empty() {
        "()".to_owned()
    } else {
        let items = authors
            .iter()
            .map(|a| format!("\"{}\"", escape_typst_string(a)))
            .collect::<Vec<_>>()
            .join(", ");
        format!("({items},)")
    };

    let footer_rule = "footer: context align(center, text(size: 9pt, fill: rgb(\"#666666\"))[#counter(page).display()])";
    let _ = with_footer;

    let (typst_lang, typst_region) = split_typst_lang_region(lang);
    let region_arg = typst_region
        .as_deref()
        .map(|r| format!(", region: \"{}\"", escape_typst_string(r)))
        .unwrap_or_default();

    format!(
        "#set document(title: \"{}\", author: {author_tuple})\n\
#set page(paper: \"us-letter\", margin: (top: 1in, bottom: 1in, left: 0.75in, right: 0.75in), {footer_rule})\n\
#set text(font: (\"Libertinus Serif\", \"New Computer Modern\"), size: 11pt, fill: rgb(\"#222222\"), lang: \"{}\"{region_arg})\n\
#show raw: set text(font: (\"DejaVu Sans Mono\",), size: 9pt)\n\
#set par(leading: 0.65em, spacing: 0.85em)\n\
#show heading: set text(fill: rgb(\"#333333\"), weight: \"bold\")\n\
#show heading.where(level: 1): set text(size: 18pt)\n\
#show heading.where(level: 2): set text(size: 15pt)\n\
#show heading.where(level: 3): set text(size: 13pt)\n\
#show heading.where(level: 4): set text(size: 11pt)\n\
#show link: set text(fill: rgb(\"#1a0dab\"))\n\n",
        escape_typst_string(title),
        escape_typst_string(&typst_lang)
    )
}

fn split_typst_lang_region(bcp47: &str) -> (String, Option<String>) {
    let mut parts = bcp47.split('-').filter(|p| !p.is_empty());
    let lang = parts
        .next()
        .filter(|p| (2..=3).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphabetic()))
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "en".to_owned());
    let region = parts
        .find(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic()))
        .map(str::to_ascii_uppercase);
    (lang, region)
}

fn render_chapter_html_to_typst(
    raw_html: &str,
    fallback_title: &str,
    chapter_dir: &Path,
    oebps: &Path,
) -> String {
    let doc = Html::parse_document(raw_html);
    let root_el = find_body_or_root_element(&doc);

    let has_h1 = Selector::parse("h1")
        .ok()
        .is_some_and(|sel| root_el.select(&sel).next().is_some());

    let mut out = String::new();
    if !has_h1 && !fallback_title.trim().is_empty() {
        out.push_str(&format!(
            "#heading(level: 1)[{}]\n\n",
            escape_typst_text(fallback_title.trim())
        ));
    }

    let ctx = RenderContext { chapter_dir, oebps };

    render_children(root_el, &ctx, &mut out, false);

    out
}

struct RenderContext<'a> {
    chapter_dir: &'a Path,
    oebps: &'a Path,
}

fn find_body_or_root_element(doc: &Html) -> ElementRef<'_> {
    if let Ok(sel) = Selector::parse("div#sbo-rt-content")
        && let Some(el) = doc.select(&sel).next()
    {
        return el;
    }
    if let Ok(sel) = Selector::parse("body")
        && let Some(el) = doc.select(&sel).next()
    {
        return el;
    }
    doc.root_element()
}

fn render_children(
    parent: ElementRef<'_>,
    ctx: &RenderContext<'_>,
    out: &mut String,
    inline_only: bool,
) {
    for child in parent.children() {
        match child.value() {
            Node::Text(text) => {
                if inline_only {
                    out.push_str(&escape_typst_text(&collapse_inline_ws(text)));
                } else {
                    let collapsed = collapse_inline_ws(text);
                    if !collapsed.trim().is_empty() || (!out.ends_with('\n') && !out.is_empty()) {
                        out.push_str(&escape_typst_text(&collapsed));
                    }
                }
            }
            Node::Element(_) => {
                if let Some(child_el) = ElementRef::wrap(child) {
                    render_element(child_el, ctx, out, inline_only);
                }
            }
            _ => {}
        }
    }
}

fn render_element(
    elem_ref: ElementRef<'_>,
    ctx: &RenderContext<'_>,
    out: &mut String,
    inline_only: bool,
) {
    let el = elem_ref.value();
    let tag = el.name().to_ascii_lowercase();
    match tag.as_str() {
        "script" | "style" | "head" | "meta" | "link" | "title" | "noscript" => {}
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag[1..].parse::<usize>().unwrap_or(1).clamp(1, 6);
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                ensure_block_break(out);
                out.push_str(&format!("#heading(level: {level})[{trimmed}]\n\n"));
            }
        }
        "p" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                ensure_block_break(out);
                out.push_str(trimmed);
                out.push_str("\n\n");
            }
        }
        "br" => {
            out.push_str("#linebreak()");
        }
        "hr" => {
            ensure_block_break(out);
            out.push_str(
                "#v(6pt)\n#line(length: 100%, stroke: 0.5pt + rgb(\"#dddddd\"))\n#v(6pt)\n\n",
            );
        }
        "strong" | "b" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            if !inner.trim().is_empty() {
                out.push_str(&format!("#strong[{}]", inner.trim()));
            }
        }
        "em" | "i" | "cite" | "var" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            if !inner.trim().is_empty() {
                out.push_str(&format!("#emph[{}]", inner.trim()));
            }
        }
        "u" | "ins" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            if !inner.trim().is_empty() {
                out.push_str(&format!("#underline[{}]", inner.trim()));
            }
        }
        "s" | "del" | "strike" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            if !inner.trim().is_empty() {
                out.push_str(&format!("#strike[{}]", inner.trim()));
            }
        }
        "sup" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            if !inner.trim().is_empty() {
                out.push_str(&format!("#super[{}]", inner.trim()));
            }
        }
        "sub" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            if !inner.trim().is_empty() {
                out.push_str(&format!("#sub[{}]", inner.trim()));
            }
        }
        "code" | "kbd" | "samp" | "tt" => {
            let raw_text = collect_raw_text(elem_ref);
            if !raw_text.is_empty() {
                out.push_str(&format!(
                    "#box(fill: rgb(\"#f5f5f5\"), inset: (x: 2pt, y: 0pt), outset: (y: 1.5pt), radius: 2pt)[#raw(\"{}\", block: false)]",
                    escape_typst_string(&raw_text)
                ));
            }
        }
        "pre" => {
            let raw_text = collect_raw_text(elem_ref);
            let trimmed = raw_text.trim_matches('\n');
            let lang = find_code_lang(elem_ref);
            ensure_block_break(out);
            let lang_arg = lang
                .as_deref()
                .map(|l| format!(", lang: \"{}\"", escape_typst_string(l)))
                .unwrap_or_default();
            out.push_str(&format!(
                "#block(fill: rgb(\"#f5f5f5\"), stroke: 0.5pt + rgb(\"#dddddd\"), radius: 3pt, inset: 8pt, width: 100%, breakable: true)[#raw(\"{}\", block: true{lang_arg})]\n\n",
                escape_typst_string(trimmed)
            ));
        }
        "a" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            let label = inner.trim();
            if label.is_empty() {
                return;
            }
            if let Some(href) = attr_value(el, "href")
                && (href.starts_with("http://")
                    || href.starts_with("https://")
                    || href.starts_with("mailto:"))
            {
                out.push_str(&format!(
                    "#link(\"{}\")[{label}]",
                    escape_typst_string(&href)
                ));
            } else {
                out.push_str(label);
            }
        }
        "ul" => {
            render_list(elem_ref, ctx, out, false);
        }
        "ol" => {
            render_list(elem_ref, ctx, out, true);
        }
        "blockquote" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, false);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                ensure_block_break(out);
                out.push_str(&format!(
                    "#block(inset: (left: 10pt, top: 4pt, bottom: 4pt), stroke: (left: 2.5pt + rgb(\"#dddddd\")))[#text(fill: rgb(\"#555555\"), style: \"italic\")[{trimmed}]]\n\n"
                ));
            }
        }
        "dl" => {
            ensure_block_break(out);
            render_children(elem_ref, ctx, out, false);
            ensure_block_break(out);
        }
        "dt" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, true);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                ensure_block_break(out);
                out.push_str(&format!("#strong[{trimmed}]\n\n"));
            }
        }
        "dd" => {
            let mut inner = String::new();
            render_children(elem_ref, ctx, &mut inner, false);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                ensure_block_break(out);
                out.push_str(&format!("#pad(left: 1.5em)[{trimmed}]\n\n"));
            }
        }
        "table" => {
            render_table(elem_ref, ctx, out);
        }
        "figure" => {
            render_figure(elem_ref, ctx, out);
        }
        "img" => {
            let rendered = render_image_elem(el, ctx);
            if inline_only {
                out.push_str(&rendered);
            } else {
                ensure_block_break(out);
                out.push_str(&format!("#align(center)[{rendered}]\n\n"));
            }
        }
        "svg" => {
            if let Some(rendered) = render_svg_elem(elem_ref, ctx) {
                if inline_only {
                    out.push_str(&rendered);
                } else {
                    ensure_block_break(out);
                    out.push_str(&format!("#align(center)[{rendered}]\n\n"));
                }
            }
        }
        "div" | "aside" | "section" | "article" | "main" | "header" | "footer" => {
            if let Some((bg, border)) = callout_colors(el) {
                let mut inner = String::new();
                render_children(elem_ref, ctx, &mut inner, false);
                let trimmed = inner.trim();
                if !trimmed.is_empty() {
                    ensure_block_break(out);
                    out.push_str(&format!(
                        "#block(fill: rgb(\"{bg}\"), stroke: (left: 3.5pt + rgb(\"{border}\")), radius: 3pt, inset: 10pt, width: 100%, breakable: true)[{trimmed}]\n\n"
                    ));
                }
            } else {
                render_children(elem_ref, ctx, out, inline_only);
                if !inline_only {
                    ensure_block_break(out);
                }
            }
        }
        _ => {
            render_children(elem_ref, ctx, out, inline_only);
        }
    }
}

fn render_list(node: ElementRef<'_>, ctx: &RenderContext<'_>, out: &mut String, ordered: bool) {
    let mut items = Vec::new();
    for child in node.children() {
        if let Some(child_el) = ElementRef::wrap(child)
            && child_el.value().name().eq_ignore_ascii_case("li")
        {
            let mut item_body = String::new();
            render_children(child_el, ctx, &mut item_body, false);
            let trimmed = item_body.trim();
            if !trimmed.is_empty() {
                items.push(format!("[{trimmed}]"));
            }
        }
    }

    if items.is_empty() {
        return;
    }

    ensure_block_break(out);
    let func = if ordered { "enum" } else { "list" };
    out.push_str(&format!("#{func}({})\n\n", items.join(", ")));
}

fn render_figure(node: ElementRef<'_>, ctx: &RenderContext<'_>, out: &mut String) {
    let mut img_part: Option<String> = None;
    let mut caption_part = String::new();
    let mut other_part = String::new();

    for child in node.children() {
        if let Some(child_el) = ElementRef::wrap(child) {
            let name = child_el.value().name().to_ascii_lowercase();
            if name == "img" && img_part.is_none() {
                img_part = Some(render_image_elem(child_el.value(), ctx));
                continue;
            }
            if name == "svg"
                && img_part.is_none()
                && let Some(rendered) = render_svg_elem(child_el, ctx)
            {
                img_part = Some(rendered);
                continue;
            }
            if name == "figcaption" {
                render_children(child_el, ctx, &mut caption_part, true);
                continue;
            }
            render_element(child_el, ctx, &mut other_part, false);
        } else if let Node::Text(t) = child.value() {
            other_part.push_str(&escape_typst_text(&collapse_inline_ws(t)));
        }
    }

    ensure_block_break(out);
    if let Some(body) = img_part {
        let cap = caption_part.trim();
        if cap.is_empty() {
            out.push_str(&format!("#figure([{body}])\n\n"));
        } else {
            out.push_str(&format!(
                "#figure([{body}], caption: [#text(size: 9pt, style: \"italic\", fill: rgb(\"#666666\"))[{cap}]])\n\n"
            ));
        }
    } else {
        if !other_part.trim().is_empty() {
            out.push_str(other_part.trim());
            out.push_str("\n\n");
        }
        if !caption_part.trim().is_empty() {
            out.push_str(&format!(
                "#align(center)[#text(size: 9pt, style: \"italic\", fill: rgb(\"#666666\"))[{}]]\n\n",
                caption_part.trim()
            ));
        }
    }
}

fn render_table(node: ElementRef<'_>, ctx: &RenderContext<'_>, out: &mut String) {
    let mut tr_nodes = Vec::new();
    collect_table_rows(node, &mut tr_nodes);
    if tr_nodes.is_empty() {
        return;
    }

    let mut rows: Vec<(bool, Vec<(usize, String)>)> = Vec::new();
    let mut max_cols = 0usize;

    for tr in tr_nodes {
        let mut row_cells = Vec::new();
        let mut row_cols = 0usize;
        let mut is_header_row = false;

        for cell in tr.children() {
            let Some(cell_el) = ElementRef::wrap(cell) else {
                continue;
            };
            let cel = cell_el.value();
            let cname = cel.name().to_ascii_lowercase();
            if cname != "th" && cname != "td" {
                continue;
            }
            if cname == "th" {
                is_header_row = true;
            }
            let colspan = attr_value(cel, "colspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 32);

            let mut content = String::new();
            render_children(cell_el, ctx, &mut content, false);
            let trimmed = content.trim().to_owned();
            row_cells.push((colspan, trimmed));
            row_cols += colspan;
        }

        if !row_cells.is_empty() {
            max_cols = max_cols.max(row_cols);
            rows.push((is_header_row, row_cells));
        }
    }

    if max_cols == 0 || rows.is_empty() {
        return;
    }

    let mut rendered_cells = Vec::new();
    for (is_header, cells) in rows {
        let mut used = 0usize;
        for (colspan, body) in cells {
            used += colspan;
            let formatted = if is_header {
                format!("#strong[{body}]")
            } else {
                body
            };
            if colspan > 1 {
                rendered_cells.push(format!("table.cell(colspan: {colspan})[{formatted}]"));
            } else {
                rendered_cells.push(format!("[{formatted}]"));
            }
        }
        while used < max_cols {
            rendered_cells.push("[]".to_owned());
            used += 1;
        }
    }

    ensure_block_break(out);
    out.push_str(&format!(
        "#table(\n  columns: {max_cols},\n  inset: 6pt,\n  stroke: 0.5pt + rgb(\"#dddddd\"),\n  fill: (x, y) => if y == 0 {{ rgb(\"#f5f5f5\") }} else if calc.even(y) {{ rgb(\"#fafafa\") }} else {{ white }},\n  {}\n)\n\n",
        rendered_cells.join(", ")
    ));
}

fn collect_table_rows<'a>(node: ElementRef<'a>, out: &mut Vec<ElementRef<'a>>) {
    for child in node.children() {
        if let Some(child_el) = ElementRef::wrap(child) {
            let name = child_el.value().name().to_ascii_lowercase();
            if name == "tr" {
                out.push(child_el);
            } else if matches!(name.as_str(), "thead" | "tbody" | "tfoot") {
                collect_table_rows(child_el, out);
            }
        }
    }
}

fn render_svg_elem(node: ElementRef<'_>, ctx: &RenderContext<'_>) -> Option<String> {
    for desc in node.descendants() {
        if let Some(el) = desc.value().as_element()
            && el.name().eq_ignore_ascii_case("image")
            && let Some(href) = el
                .attrs
                .iter()
                .find(|(k, _)| {
                    (k.prefix.is_none() && &*k.local == "href")
                        || (k.prefix.as_deref() == Some("xlink") && &*k.local == "href")
                        || (k.prefix.is_none() && &*k.local == "xlink:href")
                })
                .map(|(_, v)| v.to_string())
        {
            return Some(render_image_src_and_alt(&href, "", ctx));
        }
    }
    None
}

fn render_image_elem(el: &Element, ctx: &RenderContext<'_>) -> String {
    let src = attr_value(el, "src").unwrap_or_default();
    let alt = attr_value(el, "alt").unwrap_or_default();
    render_image_src_and_alt(&src, &alt, ctx)
}

fn render_image_src_and_alt(src: &str, alt: &str, ctx: &RenderContext<'_>) -> String {
    if let Some(rel_from_oebps) = rebase_image_src(src, ctx.chapter_dir, ctx.oebps)
        && is_valid_typst_image(ctx.oebps, &rel_from_oebps)
    {
        return format!(
            "#image(\"{}\", width: auto, fit: \"contain\")",
            escape_typst_string(&format!("/{rel_from_oebps}"))
        );
    }

    let label = if alt.trim().is_empty() {
        "Image: unavailable".to_owned()
    } else {
        format!("Image: {}", alt.trim())
    };
    format!(
        "#box(fill: rgb(\"#f5f5f5\"), stroke: 0.5pt + rgb(\"#cccccc\"), inset: 4pt, radius: 2pt)[#text(size: 9pt, fill: rgb(\"#555555\"))[[{}]]]",
        escape_typst_text(&label)
    )
}

fn rebase_image_src(src: &str, chapter_dir: &Path, oebps: &Path) -> Option<String> {
    let trimmed = src.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("data:")
        || trimmed.contains('\0')
    {
        return None;
    }

    let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let decoded = percent_encoding::percent_decode_str(clean).decode_utf8_lossy();
    let canonical_oebps = fs::canonicalize(oebps).ok()?;
    let canonical_chapter_dir = fs::canonicalize(chapter_dir).ok()?;
    if !canonical_chapter_dir.starts_with(&canonical_oebps) {
        return None;
    }

    let chapter_rel = canonical_chapter_dir.strip_prefix(&canonical_oebps).ok()?;
    let mut stack: Vec<String> = chapter_rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str().map(str::to_owned),
            _ => None,
        })
        .collect();

    for seg in decoded.replace('\\', "/").split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            s => stack.push(s.to_owned()),
        }
    }

    if stack.is_empty() {
        return None;
    }
    let rel_from_oebps = stack.join("/");
    resolve_existing_contained_file(&canonical_oebps, &rel_from_oebps).ok()?;
    Some(rel_from_oebps)
}

/// Verify image path is strictly confined inside `oebps`, exists as a non-empty regular file,
/// and decodes/matches a format Typst 0.15.1 natively supports (PNG, JPEG, GIF, WebP, SVG).
fn is_valid_typst_image(oebps: &Path, rel_from_oebps: &str) -> bool {
    let Ok(path) = resolve_existing_contained_file(oebps, rel_from_oebps) else {
        return false;
    };
    let Ok(bytes) = fs::read(&path) else {
        return false;
    };
    if bytes.is_empty() {
        return false;
    }

    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &bytes[i..])
        .unwrap_or(&[]);
    if (trimmed.starts_with(b"<svg") || trimmed.starts_with(b"<?xml"))
        && let Ok(text) = std::str::from_utf8(&bytes)
        && text.contains("<svg")
    {
        return true;
    }

    let Ok(fmt) = image::guess_format(&bytes) else {
        return false;
    };
    if !matches!(
        fmt,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return false;
    }

    image::load_from_memory_with_format(&bytes, fmt).is_ok()
}

fn callout_colors(el: &Element) -> Option<(&'static str, &'static str)> {
    let class_str = attr_value(el, "class")?;
    for cls in class_str.split_whitespace() {
        match cls.to_ascii_lowercase().as_str() {
            "note" => return Some(("#e7f3ff", "#2196f3")),
            "warning" => return Some(("#fff3e0", "#ff9800")),
            "tip" => return Some(("#e8f5e9", "#4caf50")),
            "important" => return Some(("#fce4ec", "#e91e63")),
            "caution" => return Some(("#fbe9e7", "#ff5722")),
            _ => {}
        }
    }
    None
}

fn find_code_lang(node: ElementRef<'_>) -> Option<String> {
    if let Some(lang) = lang_from_class(node.value()) {
        return Some(lang);
    }
    for child in node.children() {
        if let Some(el) = child.value().as_element()
            && el.name().eq_ignore_ascii_case("code")
            && let Some(lang) = lang_from_class(el)
        {
            return Some(lang);
        }
    }
    None
}

fn lang_from_class(el: &Element) -> Option<String> {
    let class_str = attr_value(el, "class")?;
    for tok in class_str.split_whitespace() {
        if let Some(lang) = tok
            .strip_prefix("language-")
            .or_else(|| tok.strip_prefix("lang-"))
        {
            let clean: String = lang
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn collect_raw_text(node: ElementRef<'_>) -> String {
    let mut buf = String::new();
    for desc in node.descendants() {
        match desc.value() {
            Node::Text(t) => buf.push_str(t),
            Node::Element(el) if el.name().eq_ignore_ascii_case("br") => buf.push('\n'),
            _ => {}
        }
    }
    buf
}

fn collapse_inline_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn attr_value(el: &Element, name: &str) -> Option<String> {
    el.attrs
        .iter()
        .find(|(k, _)| k.prefix.is_none() && str::eq_ignore_ascii_case(&k.local, name))
        .map(|(_, v)| v.to_string())
}

fn ensure_block_break(out: &mut String) {
    if out.is_empty() {
        return;
    }
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

/// Escape all Typst markup syntax characters in plain text nodes so arbitrary book content
/// (`C++`, `#include`, `$PATH`, `[0..1]`, `@decorator`, `foo_bar`, `http://...`) never
/// triggers Typst markup parsing or compilation errors.
#[must_use]
pub fn escape_typst_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '\\' | '#' | '$' | '@' | '[' | ']' | '*' | '_' | '<' | '>' | '`' | '/' | '~' | '='
            | '+' | '-' | ':' | '.' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Escape characters inside a Typst quoted string literal `"..."`.
#[must_use]
pub fn escape_typst_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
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
