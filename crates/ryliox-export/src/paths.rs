//! Strict path-containment helpers for `OEBPS`, `Styles`, `Images`, and `book_dir`.

use percent_encoding::percent_decode_str;
use ryliox_core::{ErrorCode, RylioxError, RylioxResult};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Validate and resolve `rel` strictly inside `root` without allowing traversal (`..`,
/// percent-encoded `%2e%2e`, NUL bytes, leading `/` or `\`, drive prefixes, or symlinks
/// escaping `root`).
///
/// The target file itself does not have to exist yet, though `root` must exist and be
/// a directory. If any existing path component is a symlink whose target escapes
/// `root` (or is dangling), this fails closed with `ErrorCode::PathOutsideOutputDir`.
pub fn resolve_contained_path(root: &Path, rel: &str) -> RylioxResult<PathBuf> {
    if rel.is_empty() {
        return Err(RylioxError::new(
            ErrorCode::PathRequired,
            "Relative path cannot be empty",
        ));
    }
    if rel.contains('\0') {
        return Err(RylioxError::new(
            ErrorCode::PathOutsideOutputDir,
            "Path contains NUL byte",
        ));
    }
    if rel.starts_with('/') || rel.starts_with('\\') {
        return Err(RylioxError::new(
            ErrorCode::PathOutsideOutputDir,
            "Absolute paths are not permitted inside book package",
        ));
    }
    // Reject Windows drive prefixes (e.g. "C:foo") or backslashes used as separators.
    if rel.as_bytes().get(1) == Some(&b':') && rel.as_bytes()[0].is_ascii_alphabetic() {
        return Err(RylioxError::new(
            ErrorCode::PathOutsideOutputDir,
            "Drive-prefixed paths are not permitted inside book package",
        ));
    }

    let decoded = percent_decode_str(rel).decode_utf8_lossy();
    if contains_traversal_segment(rel) || (decoded != rel && contains_traversal_segment(&decoded)) {
        return Err(RylioxError::new(
            ErrorCode::PathOutsideOutputDir,
            format!("Path traversal rejected: {rel}"),
        ));
    }

    let canonical_root = fs::canonicalize(root).map_err(|e| {
        RylioxError::new(
            ErrorCode::InvalidOutputDir,
            format!("Book directory does not exist or is inaccessible: {e}"),
        )
    })?;
    if !canonical_root.is_dir() {
        return Err(RylioxError::new(
            ErrorCode::InvalidOutputDir,
            "Containment root is not a directory",
        ));
    }

    let normalized_rel = rel.replace('\\', "/");
    let mut current = canonical_root.clone();
    let mut saw_normal = false;

    for component in Path::new(&normalized_rel).components() {
        match component {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    RylioxError::new(ErrorCode::PathOutsideOutputDir, "Non-UTF-8 path segment")
                })?;
                if s == ".." {
                    return Err(RylioxError::new(
                        ErrorCode::PathOutsideOutputDir,
                        "Parent directory traversal rejected",
                    ));
                }
                saw_normal = true;
                current.push(seg);

                match fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            let resolved = fs::canonicalize(&current).map_err(|_| {
                                RylioxError::new(
                                    ErrorCode::PathOutsideOutputDir,
                                    "Broken symlink inside book directory",
                                )
                            })?;
                            if !resolved.starts_with(&canonical_root) {
                                return Err(RylioxError::new(
                                    ErrorCode::PathOutsideOutputDir,
                                    "Symlink target escapes book directory",
                                ));
                            }
                            current = resolved;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(RylioxError::new(
                            ErrorCode::PathOutsideOutputDir,
                            format!("Cannot inspect path component: {err}"),
                        ));
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RylioxError::new(
                    ErrorCode::PathOutsideOutputDir,
                    "Unsafe path component rejected",
                ));
            }
        }
    }

    if !saw_normal {
        return Err(RylioxError::new(
            ErrorCode::PathRequired,
            "Relative path resolves to root",
        ));
    }

    if current.exists() {
        let final_canonical = fs::canonicalize(&current).map_err(|e| {
            RylioxError::new(
                ErrorCode::PathOutsideOutputDir,
                format!("Failed to canonicalize path: {e}"),
            )
        })?;
        if !final_canonical.starts_with(&canonical_root) {
            return Err(RylioxError::new(
                ErrorCode::PathOutsideOutputDir,
                "Resolved path escapes book directory",
            ));
        }
        return Ok(final_canonical);
    }

    if !current.starts_with(&canonical_root) {
        return Err(RylioxError::new(
            ErrorCode::PathOutsideOutputDir,
            "Path escapes book directory",
        ));
    }

    Ok(current)
}

/// Resolve `rel` strictly inside `root`, requiring that it exists and is a regular file.
pub fn resolve_existing_contained_file(root: &Path, rel: &str) -> RylioxResult<PathBuf> {
    let path = resolve_contained_path(root, rel)?;
    let meta = fs::metadata(&path).map_err(|_| {
        RylioxError::new(
            ErrorCode::PathNotFound,
            format!("Contained file not found: {rel}"),
        )
    })?;
    if !meta.is_file() {
        return Err(RylioxError::new(
            ErrorCode::PathOutsideOutputDir,
            format!("Path is not a regular file: {rel}"),
        ));
    }
    Ok(path)
}

/// Validate a single filename component (no directory separators, no traversal).
pub fn validate_single_filename(name: &str) -> RylioxResult<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(RylioxError::new(
            ErrorCode::PathOutsideOutputDir,
            format!("Invalid single filename: {name}"),
        ));
    }
    Ok(trimmed)
}

fn contains_traversal_segment(raw: &str) -> bool {
    raw.split(['/', '\\']).any(|seg| seg == "..")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn rejects_traversal_paths() {
        let tmp = TempDir::new().unwrap();
        let oebps = tmp.path().join("OEBPS");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(oebps.join("Images")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        fs::write(oebps.join("Images/ok.png"), b"png").unwrap();

        assert!(resolve_existing_contained_file(&oebps, "Images/ok.png").is_ok());

        for bad in [
            "",
            "../outside/secret.txt",
            "Images/../../outside/secret.txt",
            "%2e%2e/outside/secret.txt",
            "/etc/passwd",
            "\\etc\\passwd",
            "Images/ok.png\0.png",
        ] {
            assert!(
                resolve_contained_path(&oebps, bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        let tmp = TempDir::new().unwrap();
        let oebps = tmp.path().join("OEBPS");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(oebps.join("Images")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();

        symlink(&outside, oebps.join("escape")).unwrap();
        assert!(resolve_contained_path(&oebps, "escape/secret.txt").is_err());
    }
}
