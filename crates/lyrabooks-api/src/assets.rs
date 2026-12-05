//! O'Reilly asset downloader: chapter XHTML, stylesheets, CSS `url(...)` assets,
//! and images with magic-byte extension sniffing and cooperative cancellation.

use crate::book::is_auth_or_block_error;
use crate::http_client::OreillyHttpClient;
use lyrabooks_core::{LyraBooksError, LyraBooksResult};
use regex::Regex;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock};
use url::Url;

static CSS_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"url\(\s*["']?([^)"'\s]+)["']?\s*\)"#).expect("valid CSS url regex")
});
static SAFE_FILENAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9._-]").expect("valid safe filename regex"));

/// Optional cooperative cancellation predicate (`true` = abort immediately).
pub type CancelCheck<'a> = Option<&'a (dyn Fn() -> bool + Send + Sync)>;

/// Optional progress callback `(completed, total)`.
pub type AssetProgress<'a> = Option<&'a (dyn Fn(usize, usize) + Send + Sync)>;

/// Sniff image format magic bytes to determine the canonical file extension.
#[must_use]
pub fn detect_image_ext(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG") {
        return Some(".png");
    }
    if data.starts_with(b"\xff\xd8\xff") {
        return Some(".jpg");
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some(".gif");
    }
    if data.starts_with(b"RIFF") && data.len() >= 12 && &data[8..12] == b"WEBP" {
        return Some(".webp");
    }
    let trimmed = trim_ascii_bom_start(data);
    if trimmed.starts_with(b"<svg")
        || trimmed.starts_with(b"<?xml")
        || trimmed.starts_with(b"<html")
    {
        return Some(".svg");
    }
    None
}

fn trim_ascii_bom_start(mut data: &[u8]) -> &[u8] {
    if let Some(rest) = data.strip_prefix(b"\xEF\xBB\xBF") {
        data = rest;
    }
    while let Some((first, rest)) = data.split_first() {
        if first.is_ascii_whitespace() {
            data = rest;
        } else {
            break;
        }
    }
    data
}

/// Derive a deterministic, filesystem-safe filename from an asset URL.
#[must_use]
pub fn filename_from_url(url: &str, default: &str) -> String {
    let path = Url::parse(url)
        .map(|u| u.path().to_owned())
        .unwrap_or_else(|_| url.split(['?', '#']).next().unwrap_or("").to_owned());
    let candidate = path.rsplit('/').next().unwrap_or("");
    if candidate.is_empty() {
        return default.to_owned();
    }
    let decoded = percent_encoding::percent_decode_str(candidate).decode_utf8_lossy();
    let safe = SAFE_FILENAME_RE.replace_all(&decoded, "_").into_owned();
    if safe.is_empty() || safe == "." || safe == ".." {
        default.to_owned()
    } else {
        safe
    }
}

/// Service for downloading chapter XHTML, CSS stylesheets, CSS-referenced assets, and images.
#[derive(Debug, Clone)]
pub struct AssetsService {
    http: Arc<OreillyHttpClient>,
}

impl AssetsService {
    #[must_use]
    pub fn new(http: Arc<OreillyHttpClient>) -> Self {
        Self { http }
    }

    fn check_cancelled(cancel: CancelCheck<'_>) -> LyraBooksResult<()> {
        if let Some(is_cancelled) = cancel
            && is_cancelled()
        {
            return Err(LyraBooksError::cancelled("Download cancelled by user"));
        }
        Ok(())
    }

    /// Download raw chapter XHTML/HTML content with immediate cancellation support.
    pub async fn download_chapter(
        &self,
        content_url: &str,
        cancel: CancelCheck<'_>,
    ) -> LyraBooksResult<String> {
        Self::check_cancelled(cancel)?;
        let resp = self.http.get(content_url, true).await?;
        Self::check_cancelled(cancel)?;
        self.http.ensure_success(&resp)?;

        if let Some(ct) = resp.header("content-type") {
            let ct_low = ct.to_ascii_lowercase();
            if !ct_low.is_empty()
                && !ct_low.contains("text/html")
                && !ct_low.contains("application/xhtml+xml")
                && !ct_low.contains("application/xml")
                && !ct_low.contains("text/xml")
                && !ct_low.contains("text/plain")
            {
                tracing::debug!(content_type = %ct, url = %resp.url, "Unexpected chapter Content-Type");
            }
        }

        Ok(resp.text())
    }

    /// Download a single image/binary asset, sniffing magic bytes to fix its file extension.
    pub async fn download_image(
        &self,
        url: &str,
        save_path: &Path,
        cancel: CancelCheck<'_>,
    ) -> LyraBooksResult<Option<PathBuf>> {
        Self::check_cancelled(cancel)?;
        if save_path.exists() {
            return Ok(Some(save_path.to_path_buf()));
        }

        let bytes = self.http.get_bytes(url, true).await?;
        Self::check_cancelled(cancel)?;

        if bytes.is_empty() {
            return Ok(None);
        }

        let mut final_path = save_path.to_path_buf();
        if let Some(actual_ext) = detect_image_ext(&bytes) {
            let current_ext = final_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_default();
            if current_ext != actual_ext {
                final_path.set_extension(actual_ext.trim_start_matches('.'));
            }
        }

        if let Some(parent) = final_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&final_path, &bytes).await?;
        Ok(Some(final_path))
    }

    /// Download a single CSS stylesheet to `save_path`.
    pub async fn download_css(
        &self,
        url: &str,
        save_path: &Path,
        cancel: CancelCheck<'_>,
    ) -> LyraBooksResult<()> {
        Self::check_cancelled(cancel)?;
        if save_path.exists() {
            return Ok(());
        }

        let content = self.http.get_text(url, true).await?;
        Self::check_cancelled(cancel)?;

        if let Some(parent) = save_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(save_path, content).await?;
        Ok(())
    }

    /// Download all image URLs into `oebps_dir/Images/`.
    ///
    /// Broken individual images are logged and skipped so one bad asset does not abort
    /// the whole book, whereas `UpstreamBlocked`, `AuthRequired`, `SessionRejected`,
    /// and `DownloadCancelled` propagate immediately.
    pub async fn download_all_images(
        &self,
        urls: &[String],
        oebps_dir: &Path,
        cancel: CancelCheck<'_>,
        progress: AssetProgress<'_>,
    ) -> LyraBooksResult<HashMap<String, PathBuf>> {
        let mut downloaded = HashMap::new();
        let total = urls.len();
        let images_dir = oebps_dir.join("Images");

        for (i, url) in urls.iter().enumerate() {
            Self::check_cancelled(cancel)?;
            let fallback_name = format!("image{i:03}.bin");
            let filename = filename_from_url(url, &fallback_name);
            let save_path = images_dir.join(&filename);

            match self.download_image(url, &save_path, cancel).await {
                Ok(Some(actual_path)) => {
                    downloaded.insert(url.clone(), actual_path);
                }
                Ok(None) => {
                    tracing::warn!(file = %filename, "Skipping empty image response");
                }
                Err(err) if is_auth_or_block_error(&err) => return Err(err),
                Err(err) => {
                    tracing::warn!(file = %filename, error = %err, "Skipping broken image");
                }
            }

            if let Some(cb) = progress {
                cb(i + 1, total);
            }
        }

        Ok(downloaded)
    }

    /// Download all CSS URLs as `oebps_dir/Styles/Style{i:02}.css`.
    pub async fn download_all_css(
        &self,
        urls: &[String],
        oebps_dir: &Path,
        cancel: CancelCheck<'_>,
        progress: AssetProgress<'_>,
    ) -> LyraBooksResult<HashMap<String, PathBuf>> {
        let mut downloaded = HashMap::new();
        let total = urls.len();
        let styles_dir = oebps_dir.join("Styles");

        for (i, url) in urls.iter().enumerate() {
            Self::check_cancelled(cancel)?;
            let save_path = styles_dir.join(format!("Style{i:02}.css"));
            self.download_css(url, &save_path, cancel).await?;
            downloaded.insert(url.clone(), save_path);
            if let Some(cb) = progress {
                cb(i + 1, total);
            }
        }

        Ok(downloaded)
    }

    /// Scan downloaded `Style{i:02}.css` files for relative `url(...)` references
    /// (excluding `data:`, `http`, `/`, `\`, `..`, `%2e%2e`) and download them under
    /// `oebps_dir/Styles/` with strict path-traversal containment.
    pub async fn download_css_assets(
        &self,
        css_urls: &[String],
        oebps_dir: &Path,
        cancel: CancelCheck<'_>,
    ) -> LyraBooksResult<()> {
        let styles_dir = oebps_dir.join("Styles");
        if !styles_dir.exists() {
            return Ok(());
        }
        let safe_styles_dir = tokio::fs::canonicalize(&styles_dir).await?;

        for (i, css_url) in css_urls.iter().enumerate() {
            Self::check_cancelled(cancel)?;
            let css_path = safe_styles_dir.join(format!("Style{i:02}.css"));
            if !css_path.is_file() {
                continue;
            }
            let css_text = tokio::fs::read_to_string(&css_path).await?;
            let refs = extract_safe_css_urls(&css_text);

            for raw_ref in refs {
                Self::check_cancelled(cancel)?;
                let Some(rel_path) = sanitize_css_relative_path(&raw_ref) else {
                    continue;
                };
                let save_path = safe_styles_dir.join(&rel_path);
                if !save_path.starts_with(&safe_styles_dir) {
                    continue;
                }
                if save_path.exists() {
                    continue;
                }

                let asset_url = match Url::parse(css_url).and_then(|base| base.join(&raw_ref)) {
                    Ok(u) => u.to_string(),
                    Err(_) => {
                        let base = css_url
                            .rsplit_once('/')
                            .map_or(css_url.as_str(), |(b, _)| b);
                        format!("{base}/{raw_ref}")
                    }
                };

                match self.download_image(&asset_url, &save_path, cancel).await {
                    Ok(_) => {}
                    Err(err) if is_auth_or_block_error(&err) => return Err(err),
                    Err(err) => {
                        tracing::warn!(asset = %raw_ref, error = %err, "Skipping broken CSS asset");
                    }
                }
            }
        }

        Ok(())
    }
}

/// Extract relative `url(...)` references from CSS text, filtering unsafe schemes and prefixes.
#[must_use]
pub fn extract_safe_css_urls(css_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for cap in CSS_URL_RE.captures_iter(css_text) {
        let raw = cap[1].trim();
        if raw.is_empty() {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("data:")
            || lower.starts_with("http:")
            || lower.starts_with("https:")
            || raw.starts_with('/')
            || raw.starts_with('\\')
            || raw.contains('\\')
            || raw.contains('\0')
            || lower.contains("%2e%2e")
        {
            continue;
        }
        if sanitize_css_relative_path(raw).is_none() {
            continue;
        }
        out.push(raw.to_owned());
    }
    out
}

fn sanitize_css_relative_path(raw_ref: &str) -> Option<PathBuf> {
    let without_query = raw_ref.split(['?', '#']).next().unwrap_or("").trim();
    if without_query.is_empty() || without_query.starts_with('/') || without_query.starts_with('\\')
    {
        return None;
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(without_query).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_image_ext_sniffs_all_supported_formats() {
        assert_eq!(detect_image_ext(b"\x89PNG\r\n\x1a\nrest"), Some(".png"));
        assert_eq!(detect_image_ext(b"\xff\xd8\xff\xe0rest"), Some(".jpg"));
        assert_eq!(detect_image_ext(b"GIF87a..."), Some(".gif"));
        assert_eq!(detect_image_ext(b"GIF89a..."), Some(".gif"));
        assert_eq!(
            detect_image_ext(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some(".webp")
        );
        assert_eq!(detect_image_ext(b"RIFF\x00\x00\x00\x00WAVEfmt "), None);
        assert_eq!(detect_image_ext(b"  \n<svg xmlns='...'>"), Some(".svg"));
        assert_eq!(detect_image_ext(b"<?xml version='1.0'?>"), Some(".svg"));
        assert_eq!(detect_image_ext(b"\x00\x01\x02\x03"), None);
    }

    #[test]
    fn css_url_extraction_blocks_traversal_and_external_refs() {
        let css = r#"
            @font-face { src: url("fonts/JetBrainsMono.woff2?v=1#iefix"); }
            .bg { background: url('images/bg.png'); }
            .data { background: url(data:image/png;base64,AAAA); }
            .ext { background: url(https://evil.com/a.png); }
            .abs { background: url(/etc/passwd); }
            .trav { background: url(../../secret.png); }
            .enc { background: url(%2e%2e/secret.png); }
            .win { background: url(..\secret.png); }
        "#;
        let refs = extract_safe_css_urls(css);
        assert_eq!(
            refs,
            vec!["fonts/JetBrainsMono.woff2?v=1#iefix", "images/bg.png"]
        );
    }

    #[test]
    fn filename_from_url_strips_query_and_unsafe_chars() {
        assert_eq!(
            filename_from_url(
                "https://cdn.oreillystatic.com/img/fig 1.png?w=800#top",
                "fallback.bin"
            ),
            "fig_1.png"
        );
        assert_eq!(
            filename_from_url("https://cdn.oreillystatic.com/", "fallback.bin"),
            "fallback.bin"
        );
    }
}
