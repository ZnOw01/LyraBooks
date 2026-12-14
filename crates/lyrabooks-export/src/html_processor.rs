//! HTML/XHTML sanitization, link/image rewriting, and EPUB 3 XHTML wrapping.

use crate::paths::{
    resolve_contained_path, resolve_existing_contained_file, validate_single_filename,
};
use lyrabooks_core::{ErrorCode, LyraBooksError, LyraBooksResult, sanitize_filename};
use regex::Regex;
use scraper::node::{Element, Node};
use scraper::{ElementRef, Html, Selector, StrTendril};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use tracing::debug;
use url::Url;

pub const DEFAULT_LANGUAGE: &str = "en";

/// HTML5 void elements that must be self-closed for valid XHTML output.
pub const VOID_TAGS: &[&str] = &[
    "br", "img", "input", "meta", "link", "hr", "source", "track", "wbr", "area", "base", "col",
    "embed", "param",
];

static LANGUAGE_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z]{2,3}(?:-[A-Za-z0-9]{1,8})*$").expect("valid regex"));

static SAFE_STEM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_-]").expect("valid regex"));

static SAFE_FILENAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9._-]").expect("valid regex"));

static VALID_ENTITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:#[0-9]+;|#x[0-9a-fA-F]+;|[A-Za-z][A-Za-z0-9]*;)").expect("valid regex")
});

static CSS_CONTENT_RULE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([^{}]+?)\s*\{[^}]*?content\s*:\s*url\(\s*["']?([^)"']+)["']?\s*\)[^}]*\}"#)
        .expect("valid regex")
});

static CSS_CONTENT_URL_REPLACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"content\s*:\s*url\([^)]+\)").expect("valid regex"));

static PSEUDO_ELEMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"::?(?:before|after)").expect("valid regex"));

/// Return a valid BCP-47 language tag, or `"en"` when missing or malformed.
#[must_use]
pub fn book_language(language: Option<&str>) -> String {
    let tag = language
        .map(|raw| raw.trim().replace('_', "-"))
        .unwrap_or_default();
    if LANGUAGE_TAG_RE.is_match(&tag) {
        tag
    } else {
        DEFAULT_LANGUAGE.to_owned()
    }
}

/// Result of processing a chapter's raw HTML into sanitized XHTML body markup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessedHtml {
    pub content: String,
    pub images: Vec<String>,
}

/// Processes O'Reilly chapter HTML into EPUB 3 XHTML fragments and full XHTML documents.
#[derive(Debug, Default, Clone, Copy)]
pub struct HtmlProcessor;

impl HtmlProcessor {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Process raw chapter HTML into clean XHTML body markup and collect image source URLs.
    #[must_use]
    pub fn process(
        &self,
        html: &str,
        book_id: &str,
        skip_images: bool,
        path_prefix: &str,
    ) -> ProcessedHtml {
        let mut doc = Html::parse_document(html);

        let (xhtml, images) = transform_dom(&mut doc, book_id, skip_images, path_prefix);

        ProcessedHtml {
            content: xhtml,
            images,
        }
    }

    /// Wrap processed XHTML fragment content into a complete EPUB 3 XHTML document.
    #[must_use]
    pub fn wrap_xhtml(
        &self,
        content: &str,
        css_files: &[String],
        title: &str,
        language: &str,
    ) -> String {
        let lang = book_language(Some(language));
        let css_links = css_files
            .iter()
            .map(|css| {
                format!(
                    "<link href=\"{}\" rel=\"stylesheet\" type=\"text/css\" />",
                    escape_xml_attr(css)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let safe_title = escape_xml_text(title);
        let trimmed = content.trim();
        let is_body = (trimmed.starts_with("<body>") || trimmed.starts_with("<body "))
            && trimmed.ends_with("</body>");
        let (open, close) = if is_body {
            ("", "")
        } else {
            ("<body>", "</body>")
        };

        let css_section = if css_links.is_empty() {
            String::new()
        } else {
            format!("{css_links}\n")
        };

        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<!DOCTYPE html>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{lang}\" xml:lang=\"{lang}\">\n\
<head>\n\
<title>{safe_title}</title>\n\
{css_section}<style type=\"text/css\">\n\
body{{margin:1em;background-color:transparent!important;}}\n\
#sbo-rt-content *{{text-indent:0pt!important;}}\n\
</style>\n\
</head>\n\
{open}\n\
{content}\n\
{close}\n\
</html>"
        )
    }

    /// Inline CSS `content: url(...)` pseudo-element images as `<img>` tags in XHTML files,
    /// copying local referenced images strictly from `OEBPS/Styles` into `OEBPS/Images/`.
    ///
    /// Fails closed on any CSS `url(...)` path traversal (`..`, NUL, leading `/`, symlink escape).
    pub fn inline_css_content_images(&self, oebps: &Path) -> LyraBooksResult<()> {
        let styles_dir = oebps.join("Styles");
        if !styles_dir.exists() {
            return Ok(());
        }
        let styles_dir = resolve_contained_path(oebps, "Styles")?;
        if !styles_dir.is_dir() {
            return Ok(());
        }
        let images_dir = resolve_contained_path(oebps, "Images")?;

        let mut css_paths: Vec<_> = fs::read_dir(&styles_dir)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("Style") && n.ends_with(".css"))
            })
            .collect();
        css_paths.sort();

        let mut rules: Vec<(String, String, bool)> = Vec::new();
        for css_path in css_paths {
            let css_text = fs::read_to_string(&css_path)?;
            let found = extract_css_content_url_rules(&css_text, oebps, &styles_dir, &images_dir)?;
            if !found.is_empty() {
                rules.extend(found);
                let cleaned = CSS_CONTENT_URL_REPLACE_RE
                    .replace_all(&css_text, "content:\"\"")
                    .into_owned();
                fs::write(&css_path, cleaned)?;
            }
        }

        if rules.is_empty() {
            return Ok(());
        }

        let root = fs::canonicalize(oebps)?;
        for path in crate::epub::collect_files_with_ext(&root, "xhtml")? {
            let rel = path.strip_prefix(&root).map_err(|_| {
                LyraBooksError::new(ErrorCode::PathOutsideOutputDir, "Invalid chapter path")
            })?;
            if rel == Path::new("nav.xhtml") {
                continue;
            }
            let prefix = "../".repeat(rel.components().count() - 1);
            inject_images_into_xhtml(&path, &prefix, &rules)?;
        }

        Ok(())
    }

    /// Escape bare `&` characters not starting a valid XML/HTML entity, skipping `<![CDATA[...]]>`.
    #[must_use]
    pub fn escape_bare_ampersands(text: &str) -> String {
        escape_bare_ampersands(text)
    }

    /// Convert HTML5 void elements (`<img>`, `<br>`, etc.) to self-closing XHTML form without `/ />`.
    #[must_use]
    pub fn self_close_void_tags(html_str: &str) -> String {
        self_close_void_tags(html_str)
    }

    /// Compute a stable, filesystem-safe image filename matching `AssetsService` (`_filename_from_url`).
    #[must_use]
    pub fn asset_filename_from_url(url: &str, default: &str) -> String {
        asset_filename_from_url(url, default)
    }

    /// Compute a disambiguated image filename (`<stem>-.<ext>`) from a remote URL.
    #[must_use]
    pub fn image_filename_from_url(url: &str) -> Option<String> {
        image_filename_from_url(url)
    }

    /// Rewrite a single `src` URL into `(Images/<safe_name>, absolute_url)`.
    #[must_use]
    pub fn rewrite_image_value(url: &str, base_url: &str) -> (String, String) {
        rewrite_image_value(url, base_url)
    }

    /// Rewrite a `srcset` attribute into `(rewritten_srcset, original_urls)`.
    #[must_use]
    pub fn rewrite_srcset_value(srcset: &str, base_url: &str) -> (String, Vec<String>) {
        rewrite_srcset_value(srcset, base_url)
    }

    /// Rewrite a chapter `href` string to a local `.xhtml` reference.
    #[must_use]
    pub fn rewrite_href(url: &str, book_id: &str) -> String {
        rewrite_href_string(url, book_id)
    }
}

/// Compute a stable, on-disk-safe filename for a URL (matches `AssetsPlugin._filename_from_url`).
#[must_use]
pub fn asset_filename_from_url(url: &str, default: &str) -> String {
    let path_str = if let Ok(parsed) = Url::parse(url) {
        parsed.path().to_owned()
    } else {
        url.split(['?', '#']).next().unwrap_or("").to_owned()
    };

    let raw_candidate = path_str.rsplit('/').next().unwrap_or("");
    let candidate = percent_encoding::percent_decode_str(raw_candidate).decode_utf8_lossy();
    if candidate.is_empty() || candidate == "." || candidate == ".." {
        return safe_fallback_filename(default);
    }

    let safe = SAFE_FILENAME_RE.replace_all(&candidate, "_").into_owned();
    let trimmed = safe.trim_matches('.');
    if trimmed.is_empty() || safe == "." || safe == ".." {
        safe_fallback_filename(default)
    } else {
        safe
    }
}

fn safe_fallback_filename(default: &str) -> String {
    let raw = default.split(['?', '#']).next().unwrap_or("asset.bin");
    let candidate = raw.rsplit('/').next().unwrap_or("asset.bin");
    let safe = SAFE_FILENAME_RE.replace_all(candidate, "_").into_owned();
    if safe.is_empty() || safe == "." || safe == ".." {
        "asset.bin".to_owned()
    } else {
        safe
    }
}

/// Return a disambiguated filename (`<stem>-.<ext>`) for a remote image URL.
#[must_use]
pub fn image_filename_from_url(url: &str) -> Option<String> {
    if url.is_empty() {
        return None;
    }
    let path_str = if let Ok(parsed) = Url::parse(url) {
        parsed.path().to_owned()
    } else {
        url.split(['?', '#']).next().unwrap_or("").to_owned()
    };
    if path_str.is_empty() || path_str == "/" {
        return None;
    }
    let basename = path_str.rsplit('/').next()?;
    let (stem, ext) = basename.rsplit_once('.')?;
    let safe_stem = SAFE_STEM_RE
        .replace_all(stem, "_")
        .trim_matches('_')
        .to_owned();
    if safe_stem.is_empty() {
        return None;
    }
    let safe_ext = SAFE_FILENAME_RE
        .replace_all(&ext.to_ascii_lowercase(), "_")
        .into_owned();
    if safe_ext.is_empty() {
        return None;
    }
    Some(format!("{safe_stem}-.{safe_ext}"))
}

#[must_use]
pub fn rewrite_image_value(url: &str, base_url: &str) -> (String, String) {
    if url.is_empty() {
        return (String::new(), String::new());
    }
    let absolute = if !base_url.is_empty() {
        Url::parse(base_url)
            .and_then(|base| base.join(url))
            .map_or_else(|_| url.to_owned(), String::from)
    } else {
        url.to_owned()
    };
    let filename = image_filename_from_url(&absolute).unwrap_or_else(|| "image.bin".to_owned());
    (format!("Images/{filename}"), absolute)
}

#[must_use]
pub fn rewrite_srcset_value(srcset: &str, base_url: &str) -> (String, Vec<String>) {
    if srcset.is_empty() {
        return (String::new(), Vec::new());
    }
    let mut rewritten = Vec::new();
    let mut originals = Vec::new();
    for chunk in srcset.split(',') {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        let mut parts = chunk.split_whitespace();
        let Some(url_part) = parts.next() else {
            continue;
        };
        let descriptor = parts.next().unwrap_or("");
        let (local, original) = rewrite_image_value(url_part, base_url);
        if descriptor.is_empty() {
            rewritten.push(local);
        } else {
            rewritten.push(format!("{local} {descriptor}"));
        }
        originals.push(original);
    }
    (rewritten.join(", "), originals)
}

#[must_use]
pub fn rewrite_href_string(url: &str, book_id: &str) -> String {
    let rewritten = rewrite_href_raw(url, book_id);
    escape_bare_ampersands(&rewritten)
}

fn rewrite_href_raw(url: &str, book_id: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    if url.starts_with("mailto:") {
        return url.to_owned();
    }

    let mut working = if url.starts_with("http://") || url.starts_with("https://") {
        if !book_id.is_empty()
            && let Some((_, rest)) = url.rsplit_once(book_id)
        {
            rest.trim_start_matches('/').to_owned()
        } else {
            return url.to_owned();
        }
    } else {
        url.to_owned()
    };

    if working.contains(".html") {
        let (before_frag, frag) = match working.split_once('#') {
            Some((p, f)) => (p, Some(f)),
            None => (working.as_str(), None),
        };
        let (path_part, query) = match before_frag.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (before_frag, None),
        };
        let replaced_path = path_part.replace(".html", ".xhtml");
        let mut rebuilt = replaced_path;
        if let Some(q) = query {
            rebuilt.push('?');
            rebuilt.push_str(q);
        }
        if let Some(f) = frag {
            rebuilt.push('#');
            rebuilt.push_str(f);
        }
        working = rebuilt;
    }

    working
}

fn find_content_root(doc: &Html) -> ElementRef<'_> {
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

fn template_img_element() -> Element {
    let frag = Html::parse_fragment(
        "<img src=\"\" alt=\"\" width=\"\" height=\"\" viewbox=\"\" style=\"\">",
    );
    let sel = Selector::parse("img").expect("valid selector");
    frag.select(&sel)
        .next()
        .expect("img exists")
        .value()
        .clone()
}

fn get_attr_value(elem: &Element, name: &str) -> Option<String> {
    elem.attrs
        .iter()
        .find(|(k, _)| k.prefix.is_none() && str::eq_ignore_ascii_case(&k.local, name))
        .map(|(_, v)| v.to_string())
}

fn get_image_href(elem: &Element) -> Option<String> {
    elem.attrs
        .iter()
        .find(|(k, _)| {
            (k.prefix.is_none() && &*k.local == "href")
                || (k.prefix.as_deref() == Some("xlink") && &*k.local == "href")
                || (k.prefix.is_none() && &*k.local == "xlink:href")
        })
        .map(|(_, v)| v.to_string())
}

fn set_or_insert_attr(elem: &mut Element, template: &Element, local_name: &str, value: &str) {
    if let Some((_, val)) = elem
        .attrs
        .iter_mut()
        .find(|(k, _)| k.prefix.is_none() && str::eq_ignore_ascii_case(&k.local, local_name))
    {
        *val = StrTendril::from(value);
        return;
    }
    if let Some((qname, _)) = template
        .attrs
        .iter()
        .find(|(k, _)| k.prefix.is_none() && str::eq_ignore_ascii_case(&k.local, local_name))
    {
        elem.attrs.push((qname.clone(), StrTendril::from(value)));
        elem.attrs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
}

fn transform_dom(
    doc: &mut Html,
    book_id: &str,
    skip_images: bool,
    path_prefix: &str,
) -> (String, Vec<String>) {
    let root_id = find_content_root(doc).id();
    let img_tmpl = template_img_element();

    // 1. Convert <svg><image href|xlink:href="..."/></svg> (and bare <image>) to <img>
    let image_ids: Vec<_> = doc
        .tree
        .get(root_id)
        .map(|r| {
            r.descendants()
                .filter(|n| n.value().as_element().is_some_and(|e| e.name() == "image"))
                .map(|n| n.id())
                .collect()
        })
        .unwrap_or_default();

    for img_id in image_ids {
        let Some(node) = doc.tree.get(img_id) else {
            continue;
        };
        let Some(elem) = node.value().as_element() else {
            continue;
        };
        let Some(href) = get_image_href(elem).filter(|h| !h.trim().is_empty()) else {
            continue;
        };

        let parent_svg_id = node.parent().and_then(|p| {
            p.value()
                .as_element()
                .filter(|e| e.name() == "svg")
                .map(|_| p.id())
        });

        let target_id = parent_svg_id.unwrap_or(img_id);
        let mut carried_attrs: Vec<(String, String)> = vec![("src".to_owned(), href)];

        if let Some(svg_id) = parent_svg_id
            && let Some(svg_elem) = doc.tree.get(svg_id).and_then(|n| n.value().as_element())
        {
            for attr in ["width", "height", "viewbox"] {
                if let Some(val) = get_attr_value(svg_elem, attr) {
                    carried_attrs.push((attr.to_owned(), val));
                }
            }
        }

        let child_ids: Vec<_> = doc
            .tree
            .get(target_id)
            .map(|n| n.children().map(|c| c.id()).collect())
            .unwrap_or_default();
        for cid in child_ids {
            if let Some(mut c) = doc.tree.get_mut(cid) {
                c.detach();
            }
        }

        if let Some(mut target_mut) = doc.tree.get_mut(target_id)
            && let Node::Element(ref mut el) = *target_mut.value()
        {
            el.name = img_tmpl.name.clone();
            el.attrs.clear();
            for (k, v) in carried_attrs {
                set_or_insert_attr(el, &img_tmpl, &k, &v);
            }
        }
    }

    // 2. Handle <img> elements (skip or rewrite + collect)
    let img_ids: Vec<_> = doc
        .tree
        .get(root_id)
        .map(|r| {
            r.descendants()
                .filter(|n| n.value().as_element().is_some_and(|e| e.name() == "img"))
                .map(|n| n.id())
                .collect()
        })
        .unwrap_or_default();

    let mut images = Vec::new();
    if skip_images {
        for id in img_ids {
            if let Some(mut node) = doc.tree.get_mut(id) {
                node.detach();
            }
        }
    } else {
        for id in img_ids {
            let Some(mut node) = doc.tree.get_mut(id) else {
                continue;
            };
            let Node::Element(ref mut el) = *node.value() else {
                continue;
            };
            if get_attr_value(el, "alt").is_none() {
                set_or_insert_attr(el, &img_tmpl, "alt", "");
            }
            if let Some(src) = get_attr_value(el, "src")
                && !src.is_empty()
            {
                let fallback = src.rsplit('/').next().unwrap_or("asset.bin");
                let safe_name = asset_filename_from_url(&src, fallback);
                let rewritten = format!("{path_prefix}Images/{safe_name}");
                set_or_insert_attr(el, &img_tmpl, "src", &rewritten);
                images.push(src);
            }
        }
    }

    // 3. Rewrite <a href="...">
    let a_ids: Vec<_> = doc
        .tree
        .get(root_id)
        .map(|r| {
            r.descendants()
                .filter(|n| n.value().as_element().is_some_and(|e| e.name() == "a"))
                .map(|n| n.id())
                .collect()
        })
        .unwrap_or_default();

    for id in a_ids {
        let Some(mut node) = doc.tree.get_mut(id) else {
            continue;
        };
        let Node::Element(ref mut el) = *node.value() else {
            continue;
        };
        if let Some((_, val)) = el
            .attrs
            .iter_mut()
            .find(|(k, _)| k.prefix.is_none() && &*k.local == "href")
        {
            let rewritten = rewrite_href_raw(val, book_id);
            *val = StrTendril::from(rewritten.as_str());
        }
    }

    // 4. <style data-template="..."> -> CDATA + strip data-template
    let style_ids: Vec<_> = doc
        .tree
        .get(root_id)
        .map(|r| {
            r.descendants()
                .filter(|n| {
                    n.value().as_element().is_some_and(|e| {
                        e.name() == "style" && get_attr_value(e, "data-template").is_some()
                    })
                })
                .map(|n| n.id())
                .collect()
        })
        .unwrap_or_default();

    for id in style_ids {
        let css_text = doc
            .tree
            .get(id)
            .and_then(|n| n.value().as_element())
            .and_then(|e| get_attr_value(e, "data-template"))
            .unwrap_or_default();

        let child_ids: Vec<_> = doc
            .tree
            .get(id)
            .map(|n| n.children().map(|c| c.id()).collect())
            .unwrap_or_default();
        for cid in child_ids {
            if let Some(mut c) = doc.tree.get_mut(cid) {
                c.detach();
            }
        }

        if let Some(mut node_mut) = doc.tree.get_mut(id) {
            if let Node::Element(ref mut el) = *node_mut.value() {
                el.attrs
                    .retain(|(k, _)| !(k.prefix.is_none() && &*k.local == "data-template"));
            }
            let safe_css = css_text.replace("]]>", "]]]]><![CDATA[>");
            let cdata = format!("<![CDATA[{safe_css}]]>");
            node_mut.append(Node::Text(scraper::node::Text {
                text: StrTendril::from(cdata.as_str()),
            }));
        }
    }

    // 5. Strip ibooks:* tokens from epub:type attributes
    let all_ids: Vec<_> = doc
        .tree
        .get(root_id)
        .map(|r| {
            r.descendants()
                .filter(|n| n.value().is_element())
                .map(|n| n.id())
                .collect()
        })
        .unwrap_or_default();

    for id in all_ids {
        let Some(mut node) = doc.tree.get_mut(id) else {
            continue;
        };
        let Node::Element(ref mut el) = *node.value() else {
            continue;
        };
        let idx = el.attrs.iter().position(|(k, _)| {
            (k.prefix.is_none() && &*k.local == "epub:type")
                || (k.prefix.as_deref() == Some("epub") && &*k.local == "type")
        });
        if let Some(i) = idx {
            let current = el.attrs[i].1.to_string();
            if current.contains("ibooks:") {
                let filtered: Vec<&str> = current
                    .split_whitespace()
                    .filter(|tok| !tok.starts_with("ibooks:"))
                    .collect();
                if filtered.is_empty() {
                    el.attrs.remove(i);
                } else {
                    el.attrs[i].1 = StrTendril::from(filtered.join(" ").as_str());
                }
            }
        }
    }

    let raw_serialized = doc
        .tree
        .get(root_id)
        .and_then(ElementRef::wrap)
        .map(|el| el.html())
        .unwrap_or_default();

    (finalize_xhtml_fragment(&raw_serialized), images)
}

fn finalize_xhtml_fragment(raw: &str) -> String {
    // html5ever encodes U+00A0 as &nbsp;, which is undefined in strict XML/XHTML5 without DTD.
    let xml_nbsp = raw.replace("&nbsp;", "&#160;");
    let void_closed = self_close_void_tags(&xml_nbsp);
    escape_bare_ampersands(&void_closed)
}

/// Self-close HTML5 void tags cleanly without producing `/ />`, respecting quoted attributes.
fn self_close_void_tags(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len() + 32);
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Preserve CDATA, comments, processing instructions, doctypes verbatim
            if input[i..].starts_with("<![CDATA[")
                && let Some(end) = input[i..].find("]]>")
            {
                out.push_str(&input[i..i + end + 3]);
                i += end + 3;
                continue;
            }
            if input[i..].starts_with("<!--")
                && let Some(end) = input[i..].find("-->")
            {
                out.push_str(&input[i..i + end + 3]);
                i += end + 3;
                continue;
            }

            if let Some(tag_end) = find_tag_end(input, i) {
                let tag_slice = &input[i..=tag_end];
                if let Some(rewritten) = maybe_self_close_void_tag(tag_slice, &input[tag_end + 1..])
                {
                    out.push_str(&rewritten);
                    i = tag_end + 1;
                    continue;
                }
                out.push_str(tag_slice);
                i = tag_end + 1;
                continue;
            }
        }

        let ch = input[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut idx = start + 1;
    while idx < bytes.len() {
        let b = bytes[idx];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    return Some(idx);
                }
            }
        }
        idx += 1;
    }
    None
}

fn maybe_self_close_void_tag(tag_slice: &str, rest: &str) -> Option<String> {
    let inner = tag_slice.strip_prefix('<')?.strip_suffix('>')?;
    let trimmed_start = inner.trim_start();
    if trimmed_start.starts_with('/')
        || trimmed_start.starts_with('!')
        || trimmed_start.starts_with('?')
    {
        return None;
    }

    let name_end = trimmed_start
        .find(|c: char| c.is_ascii_whitespace() || c == '/')
        .unwrap_or(trimmed_start.len());
    let tag_name = &trimmed_start[..name_end];
    let lower_name = tag_name.to_ascii_lowercase();
    if !VOID_TAGS.contains(&lower_name.as_str()) {
        return None;
    }

    // If an explicit closing tag immediately follows (e.g., <img ...></img>), leave as-is.
    let closing = format!("</{lower_name}>");
    if rest
        .as_bytes()
        .get(..closing.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(closing.as_bytes()))
    {
        return None;
    }

    // Strip any trailing `/` or `/ /` artifacts outside quotes.
    let mut body = inner.trim_end();
    while body.ends_with('/') {
        body = body[..body.len() - 1].trim_end();
    }

    Some(format!("<{body} />"))
}

/// Escape bare `&` not matching valid XML/HTML entities (`&#...;`, `&#x...;`, `&name;`),
/// skipping `<![CDATA[...]]>` sections.
fn escape_bare_ampersands(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < text.len() {
        if text[i..].starts_with("<![CDATA[")
            && let Some(end) = text[i..].find("]]>")
        {
            out.push_str(&text[i..i + end + 3]);
            i += end + 3;
            continue;
        }

        if text.as_bytes()[i] == b'&' {
            let after = &text[i + 1..];
            if VALID_ENTITY_RE.is_match(after) {
                out.push('&');
            } else {
                out.push_str("&amp;");
            }
            i += 1;
            continue;
        }

        let ch = text[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn extract_css_content_url_rules(
    css_text: &str,
    oebps: &Path,
    styles_dir: &Path,
    images_dir: &Path,
) -> LyraBooksResult<Vec<(String, String, bool)>> {
    let mut results = Vec::new();

    for caps in CSS_CONTENT_RULE_RE.captures_iter(css_text) {
        let selector_raw = caps[1].trim();
        let url_ref = caps[2].trim();
        if url_ref.starts_with("data:")
            || url_ref.starts_with("http://")
            || url_ref.starts_with("https://")
        {
            continue;
        }

        // Strict path containment under Styles/ (and OEBPS/) — fails closed on traversal.
        let src_file = resolve_contained_path(styles_dir, url_ref)?;
        let canonical_oebps = fs::canonicalize(oebps)?;
        if !src_file.starts_with(&canonical_oebps) {
            return Err(LyraBooksError::new(
                ErrorCode::PathOutsideOutputDir,
                format!("CSS asset reference escapes OEBPS: {url_ref}"),
            ));
        }

        let is_before = selector_raw.contains(":before");
        let selector = PSEUDO_ELEMENT_RE
            .replace_all(selector_raw, "")
            .trim()
            .to_owned();
        if selector.is_empty() {
            continue;
        }

        let raw_name = Path::new(url_ref)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                LyraBooksError::new(
                    ErrorCode::PathOutsideOutputDir,
                    format!("Invalid CSS asset filename: {url_ref}"),
                )
            })?;
        let safe_name = sanitize_filename(raw_name);
        validate_single_filename(&safe_name)?;

        if src_file.is_file() {
            let src_verified = resolve_existing_contained_file(styles_dir, url_ref)?;
            fs::create_dir_all(images_dir)?;
            let dest = resolve_contained_path(images_dir, &safe_name)?;
            fs::copy(src_verified, dest)?;
        }

        let img_src = format!("Images/{safe_name}");
        for sel in selector.split(',') {
            let sel = sel.trim();
            if !sel.is_empty() {
                results.push((sel.to_owned(), img_src.clone(), is_before));
            }
        }
    }

    Ok(results)
}

fn inject_images_into_xhtml(
    xhtml_path: &Path,
    prefix: &str,
    rules: &[(String, String, bool)],
) -> LyraBooksResult<()> {
    let original = fs::read_to_string(xhtml_path)?;
    // Preserve leading XML declaration / DOCTYPE header so html5ever doesn't turn <?xml ...?>
    // into a bogus HTML comment.
    let (prologue, html_body) = split_xml_prologue(&original);

    let mut doc = Html::parse_document(html_body);
    let img_tmpl = template_img_element();
    let mut modified = false;

    for (selector_str, img_src, is_before) in rules {
        let Ok(selector) = Selector::parse(selector_str) else {
            debug!(
                "Skipping invalid CSS selector {:?} during inlining",
                selector_str
            );
            continue;
        };

        let matching_ids: Vec<_> = doc.select(&selector).map(|el| el.id()).collect();
        for el_id in matching_ids {
            let mut img_elem = img_tmpl.clone();
            img_elem.attrs.clear();
            set_or_insert_attr(
                &mut img_elem,
                &img_tmpl,
                "src",
                &format!("{prefix}{img_src}"),
            );
            set_or_insert_attr(&mut img_elem, &img_tmpl, "alt", "");
            set_or_insert_attr(
                &mut img_elem,
                &img_tmpl,
                "style",
                "max-width:100%;display:block;margin:0 auto",
            );

            if let Some(mut el_mut) = doc.tree.get_mut(el_id) {
                if *is_before {
                    el_mut.prepend(Node::Element(img_elem));
                } else {
                    el_mut.append(Node::Element(img_elem));
                }
                modified = true;
            }
        }
    }

    if modified {
        // Ensure <html> retains EPUB namespaces if html5ever parsed it without them
        ensure_html_namespaces(&mut doc, &original);
        let serialized = doc.root_element().html();
        let finalized = finalize_xhtml_fragment(&serialized);
        let combined = if prologue.is_empty() {
            finalized
        } else {
            format!("{prologue}{finalized}")
        };
        fs::write(xhtml_path, combined)?;
    }

    Ok(())
}

fn split_xml_prologue(src: &str) -> (&str, &str) {
    let mut offset = 0;
    let trimmed = src.trim_start();
    let leading_ws = src.len() - trimmed.len();
    offset += leading_ws;

    if src[offset..].starts_with("<?xml")
        && let Some(end) = src[offset..].find("?>")
    {
        offset += end + 2;
        while src[offset..].starts_with('\n') || src[offset..].starts_with('\r') {
            offset += 1;
        }
    }
    if src[offset..].starts_with("<!DOCTYPE")
        && let Some(end) = src[offset..].find('>')
    {
        offset += end + 1;
        while src[offset..].starts_with('\n') || src[offset..].starts_with('\r') {
            offset += 1;
        }
    }

    (&src[..offset], &src[offset..])
}

fn ensure_html_namespaces(doc: &mut Html, original: &str) {
    let root_id = doc.root_element().id();
    let Some(mut root_mut) = doc.tree.get_mut(root_id) else {
        return;
    };
    let Node::Element(ref mut el) = *root_mut.value() else {
        return;
    };
    if el.name() != "html" {
        return;
    }

    let tmpl =
        Html::parse_fragment("<div xmlns=\"\" xmlns:epub=\"\" lang=\"\" xml:lang=\"\"></div>");
    let sel = Selector::parse("div").expect("valid selector");
    let tmpl_el = tmpl
        .select(&sel)
        .next()
        .expect("div exists")
        .value()
        .clone();

    if get_attr_value(el, "xmlns").is_none() && original.contains("http://www.w3.org/1999/xhtml") {
        set_or_insert_attr(el, &tmpl_el, "xmlns", "http://www.w3.org/1999/xhtml");
    }
    if get_attr_value(el, "xmlns:epub").is_none()
        && original.contains("http://www.idpf.org/2007/ops")
    {
        set_or_insert_attr(el, &tmpl_el, "xmlns:epub", "http://www.idpf.org/2007/ops");
    }
}

pub(crate) fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn escape_xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Normalize CSS paths for `<link>` elements inside `OEBPS/`.
#[must_use]
pub fn default_css_hrefs(css_count: usize) -> Vec<String> {
    (0..css_count)
        .map(|i| format!("Styles/Style{i:02}.css"))
        .collect()
}
