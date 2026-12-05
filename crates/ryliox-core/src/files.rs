//! Filename sanitization, NFKD accent stripping, and folder slugification.

use regex::Regex;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

pub const MAX_FILENAME_BYTES: usize = 200;
pub const MAX_SLUG_CHARS: usize = 100;

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

static INVALID_FILENAME_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[<>:"/\\|\x00-\x1f]"#).expect("valid regex"));
static REMOVE_FILENAME_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[?*]").expect("valid regex"));
static WHITESPACE_RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));
static NON_SLUG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^a-z0-9]+").expect("valid regex"));

/// Strip diacritics from `text` using NFKD decomposition.
#[must_use]
pub fn remove_accents(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    text.nfkd().filter(|&ch| !is_combining_mark(ch)).collect()
}

/// Return a cross-platform safe filename:
/// - Strips control characters, leading separators, `~`, `$`
/// - Replaces `..` with `-`, `"` with `'`, removes `?` and `*`
/// - Replaces `< > : " / \ |` with `-`
/// - Appends `_` to Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`)
/// - Caps UTF-8 byte length at `MAX_FILENAME_BYTES` (200)
/// - Falls back to `"unnamed_file"` if empty
#[must_use]
pub fn sanitize_filename(name: &str) -> String {
    let mut cleaned: String = name.chars().filter(|&ch| !ch.is_control()).collect();
    cleaned = cleaned.replace(['\r', '\n', '\t'], " ");
    let trimmed_sep = cleaned.trim_start_matches(['/', '\\']);
    let trimmed_prefix = trimmed_sep.trim_start_matches('~').trim_start_matches('$');

    let replaced = trimmed_prefix.replace("..", "-").replace('"', "'");
    let removed = REMOVE_FILENAME_CHARS.replace_all(&replaced, "");
    let replaced_invalid = INVALID_FILENAME_CHARS.replace_all(&removed, "-");
    let collapsed = WHITESPACE_RUN.replace_all(&replaced_invalid, " ");
    let mut result = collapsed.trim().trim_matches('.').trim().to_owned();

    if result.is_empty() {
        return "unnamed_file".to_owned();
    }

    if let Some((stem, ext)) = result.split_once('.') {
        if is_windows_reserved(stem) {
            result = format!("{stem}_.{ext}");
        }
    } else if is_windows_reserved(&result) {
        result.push('_');
    }

    if result.len() > MAX_FILENAME_BYTES {
        let mut end = MAX_FILENAME_BYTES;
        while end > 0 && !result.is_char_boundary(end) {
            end -= 1;
        }
        result = result[..end].trim().trim_matches('.').trim().to_owned();
    }

    if result.is_empty() {
        "unnamed_file".to_owned()
    } else {
        result
    }
}

/// Return a URL- and folder-friendly lowercase ASCII slug for `name`:
/// - NFKD accent removal, lowercase, non-`[a-z0-9]` -> `-`
/// - Trims leading/trailing `-`, caps at `MAX_SLUG_CHARS` (100)
/// - Falls back to `"unnamed-folder"` if empty
#[must_use]
pub fn slugify(name: &str) -> String {
    if name.trim().is_empty() {
        return "unnamed-folder".to_owned();
    }
    let normalized = remove_accents(name).to_lowercase();
    let no_ws = normalized.replace(['\r', '\n', '\t'], " ");
    let dashed = NON_SLUG.replace_all(&no_ws, "-");
    let mut slug = dashed.trim_matches('-').to_owned();

    if slug.is_empty() {
        return "unnamed-folder".to_owned();
    }

    if slug.chars().count() > MAX_SLUG_CHARS {
        slug = slug.chars().take(MAX_SLUG_CHARS).collect::<String>();
        slug = slug.trim_end_matches('-').to_owned();
    }

    if slug.is_empty() {
        "unnamed-folder".to_owned()
    } else {
        slug
    }
}

fn is_windows_reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    WINDOWS_RESERVED.contains(&upper.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_handles_edge_cases() {
        assert_eq!(sanitize_filename(""), "unnamed_file");
        assert_eq!(sanitize_filename("."), "unnamed_file");
        assert_eq!(sanitize_filename("..."), "-");
        assert_eq!(sanitize_filename("CON"), "CON_");
        assert_eq!(sanitize_filename("con.txt"), "con_.txt");
        assert_eq!(sanitize_filename("LPT1.epub"), "LPT1_.epub");
        assert_eq!(sanitize_filename("///../secret?*.pdf"), "--secret.pdf");
        assert_eq!(
            sanitize_filename("Hello: \"World\" <1>"),
            "Hello- 'World' -1-"
        );
        assert_eq!(sanitize_filename("file\x00name\x7f"), "filename");
        let long_cjk = "编".repeat(300);
        let sanitized = sanitize_filename(&long_cjk);
        assert!(sanitized.len() <= MAX_FILENAME_BYTES);
        assert!(format!("{sanitized}.epub").len() <= 255);
    }

    #[test]
    fn slugify_strips_accents_and_caps_length() {
        assert_eq!(slugify(""), "unnamed-folder");
        assert_eq!(slugify("!!!"), "unnamed-folder");
        assert_eq!(
            slugify("Programación en Rust: Edición 2024!"),
            "programacion-en-rust-edicion-2024"
        );
        let long = "a".repeat(140);
        assert_eq!(slugify(&long).len(), MAX_SLUG_CHARS);
    }
}
