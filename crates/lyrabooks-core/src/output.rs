//! Output directory containment, symlink-safe traversal (`O_DIRECTORY | O_NOFOLLOW` on Unix,
//! component-wise `symlink_metadata` + canonical containment on non-Unix), private job staging,
//! atomic publication, and safe reveal-path verification.

use crate::error::{ErrorCode, LyraBooksError, LyraBooksResult};
use crate::files::slugify;
use crate::validators::validate_file_path;
#[cfg(unix)]
use rustix::fd::{AsFd, OwnedFd};
#[cfg(unix)]
use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, fstat, mkdirat, open, openat, renameat, statat, unlinkat,
};
use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

pub const STAGING_DIRNAME: &str = ".lyrabooks-staging";

#[cfg(unix)]
const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[cfg(unix)]
const DIR_MODE: Mode = Mode::from_bits_truncate(0o755);

/// Enforces output containment under `authorized_root` using descriptor-anchored
/// `O_DIRECTORY | O_NOFOLLOW` operations on Unix and component-wise `symlink_metadata`
/// containment checks on non-Unix platforms.
#[derive(Debug, Clone)]
pub struct OutputGuard {
    authorized_root: PathBuf,
}

impl OutputGuard {
    /// Create a guard anchored to `authorized_root` (creating it if absent).
    pub fn new(authorized_root: impl Into<PathBuf>) -> LyraBooksResult<Self> {
        let raw = authorized_root.into();
        if !raw.exists() {
            fs::create_dir_all(&raw).map_err(|e| {
                LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Cannot create authorized output root: {e}"),
                )
            })?;
        }
        let canonical = fs::canonicalize(&raw).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Invalid authorized output root: {e}"),
            )
        })?;
        Ok(Self {
            authorized_root: canonical,
        })
    }

    #[must_use]
    pub fn authorized_root(&self) -> &Path {
        &self.authorized_root
    }

    /// Validate that `dir` is inside `authorized_root`, free of symlink escapes, and writable.
    #[cfg(unix)]
    pub fn validate_output_dir(&self, dir: &Path) -> LyraBooksResult<PathBuf> {
        let normalized = self.normalize_under_root(dir)?;
        let dir_fd = self.open_or_create_dir(&normalized)?;

        let test_name = format!(".write_test_{}", uuid::Uuid::new_v4().simple());
        let test_fd = openat(
            &dir_fd,
            &test_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Output directory is not writable: {e}"),
            )
        })?;
        drop(test_fd);
        let _ = unlinkat(&dir_fd, &test_name, AtFlags::empty());

        Ok(normalized)
    }

    /// Validate that `dir` is inside `authorized_root`, free of symlink escapes, and writable.
    #[cfg(not(unix))]
    pub fn validate_output_dir(&self, dir: &Path) -> LyraBooksResult<PathBuf> {
        let normalized = self.normalize_under_root(dir)?;
        self.open_or_create_dir_checked(&normalized)?;

        let test_name = format!(".write_test_{}", uuid::Uuid::new_v4().simple());
        let test_path = normalized.join(&test_name);
        let test_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&test_path)
            .map_err(|e| {
                LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Output directory is not writable: {e}"),
                )
            })?;
        drop(test_file);
        let _ = fs::remove_file(&test_path);

        Ok(normalized)
    }

    /// Create `<output_dir>/.lyrabooks-staging/<job_id>` without following symlinks.
    #[cfg(unix)]
    pub fn create_staging_dir(&self, output_dir: &Path, job_id: &str) -> LyraBooksResult<PathBuf> {
        validate_simple_name(job_id, "job_id")?;
        let norm_out = self.normalize_under_root(output_dir)?;
        let out_fd = self.open_or_create_dir(&norm_out)?;

        match mkdirat(&out_fd, STAGING_DIRNAME, DIR_MODE) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(e) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Cannot create staging directory: {e}"),
                ));
            }
        }
        let staging_fd =
            openat(&out_fd, STAGING_DIRNAME, DIR_FLAGS, Mode::empty()).map_err(|_| {
                LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    "Refusing to use non-directory or symlinked staging root",
                )
            })?;

        let unique_name = mkdir_unique(&staging_fd, job_id)?;
        Ok(norm_out.join(STAGING_DIRNAME).join(unique_name))
    }

    /// Create `<output_dir>/.lyrabooks-staging/<job_id>` without following symlinks.
    #[cfg(not(unix))]
    pub fn create_staging_dir(&self, output_dir: &Path, job_id: &str) -> LyraBooksResult<PathBuf> {
        validate_simple_name(job_id, "job_id")?;
        let norm_out = self.normalize_under_root(output_dir)?;
        self.open_or_create_dir_checked(&norm_out)?;

        let staging_root = norm_out.join(STAGING_DIRNAME);
        match fs::create_dir(&staging_root) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Cannot create staging directory: {e}"),
                ));
            }
        }
        self.ensure_real_dir(
            &staging_root,
            "Refusing to use non-directory or symlinked staging root",
        )?;

        let unique_name = mkdir_unique_path(&staging_root, job_id)?;
        Ok(staging_root.join(unique_name))
    }

    /// Create a unique book directory under `output_dir` with `OEBPS` and `.book_id`.
    #[cfg(unix)]
    pub fn create_book_dir(
        &self,
        output_dir: &Path,
        book_id: &str,
        title: &str,
        authors: &[String],
    ) -> LyraBooksResult<PathBuf> {
        let norm_out = self.normalize_under_root(output_dir)?;
        let out_fd = self.open_or_create_dir(&norm_out)?;

        let folder_slug = book_folder_slug(book_id, title, authors);
        let book_name = mkdir_unique(&out_fd, &folder_slug)?;
        let book_fd = openat(&out_fd, &book_name, DIR_FLAGS, Mode::empty()).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to open created book directory: {e}"),
            )
        })?;

        if let Err(e) = mkdirat(&book_fd, "OEBPS", DIR_MODE) {
            drop(book_fd);
            let _ = unlinkat(&out_fd, &book_name, AtFlags::REMOVEDIR);
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to create OEBPS directory: {e}"),
            ));
        }
        let meta_res = openat(
            &book_fd,
            ".book_id",
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )
        .and_then(|fd| rustix::io::write(&fd, book_id.as_bytes()));

        if let Err(e) = meta_res {
            let _ = unlinkat(&book_fd, ".book_id", AtFlags::empty());
            let _ = unlinkat(&book_fd, "OEBPS", AtFlags::REMOVEDIR);
            drop(book_fd);
            let _ = unlinkat(&out_fd, &book_name, AtFlags::REMOVEDIR);
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to write .book_id marker: {e}"),
            ));
        }

        Ok(norm_out.join(book_name))
    }

    /// Create a unique book directory under `output_dir` with `OEBPS` and `.book_id`.
    #[cfg(not(unix))]
    pub fn create_book_dir(
        &self,
        output_dir: &Path,
        book_id: &str,
        title: &str,
        authors: &[String],
    ) -> LyraBooksResult<PathBuf> {
        let norm_out = self.normalize_under_root(output_dir)?;
        self.open_or_create_dir_checked(&norm_out)?;

        let folder_slug = book_folder_slug(book_id, title, authors);
        let book_name = mkdir_unique_path(&norm_out, &folder_slug)?;
        let book_path = norm_out.join(&book_name);
        self.ensure_real_dir(&book_path, "Failed to open created book directory")?;

        if let Err(e) = fs::create_dir(book_path.join("OEBPS")) {
            let _ = fs::remove_dir(&book_path);
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to create OEBPS directory: {e}"),
            ));
        }
        let meta_res = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(book_path.join(".book_id"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, book_id.as_bytes()));

        if let Err(e) = meta_res {
            let _ = fs::remove_file(book_path.join(".book_id"));
            let _ = fs::remove_dir(book_path.join("OEBPS"));
            let _ = fs::remove_dir(&book_path);
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to write .book_id marker: {e}"),
            ));
        }

        Ok(book_path)
    }

    /// Atomically publish `<output_dir>/.lyrabooks-staging/<job>/<book_slug>` into `<output_dir>/<target>`,
    /// appending `-2`, `-3`, ... on collision, verifying same-device and refusing symlinks.
    #[cfg(unix)]
    pub fn publish_staged_dir(
        &self,
        staged_book_dir: &Path,
        output_dir: &Path,
    ) -> LyraBooksResult<PathBuf> {
        let norm_out = self.normalize_under_root(output_dir)?;
        let norm_staged =
            self.resolve_under_root(staged_book_dir, ErrorCode::PathOutsideOutputDir)?;
        let (job_name, book_name) = parse_staged_book_parts(&norm_out, &norm_staged)?;

        let out_fd = self.open_under_root(&norm_out)?;
        let staging_fd =
            openat(&out_fd, STAGING_DIRNAME, DIR_FLAGS, Mode::empty()).map_err(|_| {
                LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    "Refusing symlinked or invalid staging directory",
                )
            })?;
        let job_fd = openat(&staging_fd, &job_name, DIR_FLAGS, Mode::empty()).map_err(|_| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Refusing symlinked or invalid staging job directory",
            )
        })?;
        let src_fd = openat(&job_fd, &book_name, DIR_FLAGS, Mode::empty()).map_err(|_| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Refusing symlinked or missing staged book directory",
            )
        })?;

        let src_stat = fstat(&src_fd).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Cannot stat staged book directory: {e}"),
            )
        })?;
        let dst_stat = fstat(&out_fd).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Cannot stat output directory: {e}"),
            )
        })?;
        if src_stat.st_dev != dst_stat.st_dev {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Cannot atomically publish across different filesystems",
            ));
        }
        drop(src_fd);

        let target_name = mkdir_unique(&out_fd, &book_name)?;
        if let Err(e) = renameat(&job_fd, &book_name, &out_fd, &target_name) {
            let _ = unlinkat(&out_fd, &target_name, AtFlags::REMOVEDIR);
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to publish staged directory atomically: {e}"),
            ));
        }

        Ok(norm_out.join(target_name))
    }

    /// Atomically publish `<output_dir>/.lyrabooks-staging/<job>/<book_slug>` into `<output_dir>/<target>`,
    /// appending `-2`, `-3`, ... on collision, refusing symlinks.
    #[cfg(not(unix))]
    pub fn publish_staged_dir(
        &self,
        staged_book_dir: &Path,
        output_dir: &Path,
    ) -> LyraBooksResult<PathBuf> {
        let norm_out = self.normalize_under_root(output_dir)?;
        let norm_staged =
            self.resolve_under_root(staged_book_dir, ErrorCode::PathOutsideOutputDir)?;
        let (job_name, book_name) = parse_staged_book_parts(&norm_out, &norm_staged)?;

        self.open_under_root_checked(&norm_out)?;
        let staging_dir = norm_out.join(STAGING_DIRNAME);
        self.ensure_real_dir(
            &staging_dir,
            "Refusing symlinked or invalid staging directory",
        )?;
        let job_dir = staging_dir.join(&job_name);
        self.ensure_real_dir(
            &job_dir,
            "Refusing symlinked or invalid staging job directory",
        )?;
        let src_dir = job_dir.join(&book_name);
        self.ensure_real_dir(
            &src_dir,
            "Refusing symlinked or missing staged book directory",
        )?;

        let mut candidate = book_name.clone();
        let mut counter = 2usize;
        loop {
            let dst_dir = norm_out.join(&candidate);
            match fs::symlink_metadata(&dst_dir) {
                Ok(_) => {
                    candidate = format!("{book_name}-{counter}");
                    counter += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match fs::rename(&src_dir, &dst_dir) {
                        Ok(()) => return Ok(dst_dir),
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                            candidate = format!("{book_name}-{counter}");
                            counter += 1;
                        }
                        Err(err) => {
                            return Err(LyraBooksError::new(
                                ErrorCode::InvalidOutputDir,
                                format!("Failed to publish staged directory atomically: {err}"),
                            ));
                        }
                    }
                }
                Err(e) => {
                    return Err(LyraBooksError::new(
                        ErrorCode::InvalidOutputDir,
                        format!(
                            "Failed to inspect destination directory '{}': {e}",
                            candidate
                        ),
                    ));
                }
            }
        }
    }

    /// Idempotently remove a `<output_dir>/.lyrabooks-staging/<job_id>` directory using descriptor-anchored
    /// traversal (`O_DIRECTORY | O_NOFOLLOW`) so symlinks are never followed.
    #[cfg(unix)]
    pub fn cleanup_staging_dir(&self, staging_dir: &Path) -> LyraBooksResult<()> {
        let norm_staging = self.resolve_under_root(staging_dir, ErrorCode::PathOutsideOutputDir)?;
        let parent = norm_staging.parent().ok_or_else(|| {
            LyraBooksError::new(ErrorCode::InvalidOutputDir, "Invalid staging path")
        })?;
        if parent.file_name().and_then(|n| n.to_str()) != Some(STAGING_DIRNAME) {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Refusing to clean up non-staging directory",
            ));
        }
        let output_dir = parent.parent().ok_or_else(|| {
            LyraBooksError::new(ErrorCode::InvalidOutputDir, "Invalid staging parent")
        })?;
        let job_name = norm_staging
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                LyraBooksError::new(ErrorCode::InvalidOutputDir, "Invalid staging job name")
            })?;
        validate_simple_name(job_name, "staging job")?;

        let out_fd = self.open_under_root(output_dir)?;
        let staging_fd = match openat(&out_fd, STAGING_DIRNAME, DIR_FLAGS, Mode::empty()) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(()),
            Err(_) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    "Refusing symlinked or non-directory staging root",
                ));
            }
        };

        let st = match statat(&staging_fd, job_name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => s,
            Err(rustix::io::Errno::NOENT) => return Ok(()),
            Err(e) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Cannot stat staging job directory: {e}"),
                ));
            }
        };
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Refusing to clean up symlinked or non-directory staging job",
            ));
        }

        remove_dir_recursive_fd(&staging_fd, job_name.as_ref()).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to remove staging directory: {e}"),
            )
        })?;
        Ok(())
    }

    /// Idempotently remove a `<output_dir>/.lyrabooks-staging/<job_id>` directory while rejecting
    /// symlinks at every traversal component.
    #[cfg(not(unix))]
    pub fn cleanup_staging_dir(&self, staging_dir: &Path) -> LyraBooksResult<()> {
        let norm_staging = self.resolve_under_root(staging_dir, ErrorCode::PathOutsideOutputDir)?;
        let parent = norm_staging.parent().ok_or_else(|| {
            LyraBooksError::new(ErrorCode::InvalidOutputDir, "Invalid staging path")
        })?;
        if parent.file_name().and_then(|n| n.to_str()) != Some(STAGING_DIRNAME) {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Refusing to clean up non-staging directory",
            ));
        }
        let output_dir = parent.parent().ok_or_else(|| {
            LyraBooksError::new(ErrorCode::InvalidOutputDir, "Invalid staging parent")
        })?;
        let job_name = norm_staging
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                LyraBooksError::new(ErrorCode::InvalidOutputDir, "Invalid staging job name")
            })?;
        validate_simple_name(job_name, "staging job")?;

        self.open_under_root_checked(output_dir)?;

        match fs::symlink_metadata(parent) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(LyraBooksError::new(
                        ErrorCode::InvalidOutputDir,
                        "Refusing symlinked or non-directory staging root",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    "Refusing symlinked or non-directory staging root",
                ));
            }
        }

        match fs::symlink_metadata(&norm_staging) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(LyraBooksError::new(
                        ErrorCode::InvalidOutputDir,
                        "Refusing to clean up symlinked or non-directory staging job",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Cannot stat staging job directory: {e}"),
                ));
            }
        }

        remove_dir_recursive_no_follow(&norm_staging).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Failed to remove staging directory: {e}"),
            )
        })?;
        Ok(())
    }

    /// Validate that a file path being revealed in the OS file manager exists and is confined
    /// inside `authorized_root` (no symlink escapes).
    pub fn validate_reveal_path(&self, path: &Path) -> LyraBooksResult<PathBuf> {
        let raw = path.to_str().ok_or_else(|| {
            LyraBooksError::new(ErrorCode::PathRequired, "Reveal path must be valid UTF-8")
        })?;
        if raw.trim().is_empty() {
            return Err(LyraBooksError::new(
                ErrorCode::PathRequired,
                "Reveal path cannot be empty",
            ));
        }
        // Check traversal patterns first
        let _ = validate_file_path(raw, None, false)?;
        let resolved = if path.is_absolute() {
            fs::canonicalize(path)
                .map_err(|_| LyraBooksError::new(ErrorCode::PathNotFound, "File does not exist"))?
        } else {
            let joined = self.authorized_root.join(path);
            fs::canonicalize(&joined)
                .map_err(|_| LyraBooksError::new(ErrorCode::PathNotFound, "File does not exist"))?
        };

        if !resolved.starts_with(&self.authorized_root) {
            return Err(LyraBooksError::new(
                ErrorCode::PathOutsideOutputDir,
                "Reveal path escapes authorized output root",
            ));
        }
        Ok(resolved)
    }

    fn normalize_lexical(&self, path: &Path) -> LyraBooksResult<PathBuf> {
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.authorized_root.join(path)
        };
        let mut prefix: Option<OsString> = None;
        let mut has_root = false;
        let mut stack: Vec<OsString> = Vec::new();
        for comp in joined.components() {
            match comp {
                Component::Prefix(p) => prefix = Some(p.as_os_str().to_os_string()),
                Component::RootDir => has_root = true,
                Component::CurDir => {}
                Component::ParentDir => {
                    if stack.pop().is_none() {
                        return Err(LyraBooksError::new(
                            ErrorCode::PathOutsideOutputDir,
                            "Path traversal above root",
                        ));
                    }
                }
                Component::Normal(s) => stack.push(s.to_os_string()),
            }
        }
        let mut out = PathBuf::new();
        if let Some(p) = prefix {
            out.push(p);
        }
        if has_root {
            out.push(Component::RootDir.as_os_str());
        }
        for part in stack {
            out.push(part);
        }
        Ok(out)
    }

    fn normalize_under_root(&self, path: &Path) -> LyraBooksResult<PathBuf> {
        self.resolve_under_root(path, ErrorCode::InvalidOutputDir)
    }

    fn resolve_under_root(
        &self,
        path: &Path,
        outside_err_code: ErrorCode,
    ) -> LyraBooksResult<PathBuf> {
        let norm = self.normalize_lexical(path)?;
        if norm.starts_with(&self.authorized_root) {
            return Ok(norm);
        }

        // Canonicalize the deepest existing ancestor that matches `self.authorized_root`
        // so symlinked system parents (e.g. macOS `/var` -> `/private/var`) and Windows
        // verbatim (`\\?\`) or 8.3 short paths compare consistently without following
        // symlinks inside `authorized_root`.
        let mut prefix = norm.clone();
        loop {
            match fs::symlink_metadata(&prefix) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !prefix.pop() {
                        return Err(LyraBooksError::new(
                            outside_err_code,
                            format!(
                                "Directory must be inside authorized output root: {}",
                                self.authorized_root.display()
                            ),
                        ));
                    }
                }
                Err(e) => {
                    return Err(LyraBooksError::new(
                        ErrorCode::InvalidOutputDir,
                        format!("Cannot inspect output path: {e}"),
                    ));
                }
            }
        }

        let mut cur = prefix.as_path();
        loop {
            let is_non_symlink = fs::symlink_metadata(cur)
                .map(|m| !m.file_type().is_symlink())
                .unwrap_or(false);
            if is_non_symlink && fs::canonicalize(cur).ok().as_ref() == Some(&self.authorized_root)
            {
                let rel = norm.strip_prefix(cur).map_err(|_| {
                    LyraBooksError::new(outside_err_code, "Path is outside authorized output root")
                })?;
                let mut resolved = self.authorized_root.clone();
                for comp in rel.components() {
                    if let Component::Normal(seg) = comp {
                        resolved.push(seg);
                    }
                }
                if !resolved.starts_with(&self.authorized_root) {
                    return Err(LyraBooksError::new(
                        outside_err_code,
                        "Path is outside authorized output root",
                    ));
                }
                return Ok(resolved);
            }
            let Some(parent) = cur.parent() else {
                return Err(LyraBooksError::new(
                    outside_err_code,
                    format!(
                        "Directory must be inside authorized output root: {}",
                        self.authorized_root.display()
                    ),
                ));
            };
            cur = parent;
        }
    }

    #[cfg(unix)]
    fn open_root_fd(&self) -> LyraBooksResult<OwnedFd> {
        open(&self.authorized_root, DIR_FLAGS, Mode::empty()).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                format!("Cannot open authorized output root: {e}"),
            )
        })
    }

    #[cfg(unix)]
    fn open_under_root(&self, path: &Path) -> LyraBooksResult<OwnedFd> {
        let rel = path.strip_prefix(&self.authorized_root).map_err(|_| {
            LyraBooksError::new(
                ErrorCode::PathOutsideOutputDir,
                "Path is outside authorized output root",
            )
        })?;
        let mut fd = self.open_root_fd()?;
        for comp in rel.components() {
            if let Component::Normal(name) = comp {
                fd = openat(&fd, name, DIR_FLAGS, Mode::empty()).map_err(|_| {
                    LyraBooksError::new(
                        ErrorCode::InvalidOutputDir,
                        "Path traverses a symlink or is not a directory",
                    )
                })?;
            }
        }
        Ok(fd)
    }

    #[cfg(unix)]
    fn open_or_create_dir(&self, path: &Path) -> LyraBooksResult<OwnedFd> {
        let rel = path.strip_prefix(&self.authorized_root).map_err(|_| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Path is outside authorized output root",
            )
        })?;
        let mut fd = self.open_root_fd()?;
        for comp in rel.components() {
            if let Component::Normal(name) = comp {
                fd = match openat(&fd, name, DIR_FLAGS, Mode::empty()) {
                    Ok(child) => child,
                    Err(rustix::io::Errno::NOENT) => {
                        mkdirat(&fd, name, DIR_MODE).map_err(|e| {
                            LyraBooksError::new(
                                ErrorCode::InvalidOutputDir,
                                format!("Cannot create directory component: {e}"),
                            )
                        })?;
                        openat(&fd, name, DIR_FLAGS, Mode::empty()).map_err(|e| {
                            LyraBooksError::new(
                                ErrorCode::InvalidOutputDir,
                                format!("Cannot open created directory component: {e}"),
                            )
                        })?
                    }
                    Err(_) => {
                        return Err(LyraBooksError::new(
                            ErrorCode::InvalidOutputDir,
                            "Path traverses a symlink or non-directory component",
                        ));
                    }
                };
            }
        }
        Ok(fd)
    }

    #[cfg(not(unix))]
    fn ensure_real_dir(&self, path: &Path, err_msg: &str) -> LyraBooksResult<()> {
        let meta = fs::symlink_metadata(path)
            .map_err(|_| LyraBooksError::new(ErrorCode::InvalidOutputDir, err_msg))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(LyraBooksError::new(ErrorCode::InvalidOutputDir, err_msg));
        }
        let canonical = fs::canonicalize(path)
            .map_err(|_| LyraBooksError::new(ErrorCode::InvalidOutputDir, err_msg))?;
        if !canonical.starts_with(&self.authorized_root) {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Path escapes authorized output root",
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn open_under_root_checked(&self, path: &Path) -> LyraBooksResult<()> {
        self.ensure_real_dir(
            &self.authorized_root,
            "Authorized output root is inaccessible or symlinked",
        )?;
        let rel = path.strip_prefix(&self.authorized_root).map_err(|_| {
            LyraBooksError::new(
                ErrorCode::PathOutsideOutputDir,
                "Path is outside authorized output root",
            )
        })?;
        let mut cur = self.authorized_root.clone();
        for comp in rel.components() {
            if let Component::Normal(name) = comp {
                cur.push(name);
                self.ensure_real_dir(&cur, "Path traverses a symlink or is not a directory")?;
            }
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn open_or_create_dir_checked(&self, path: &Path) -> LyraBooksResult<()> {
        self.ensure_real_dir(
            &self.authorized_root,
            "Authorized output root is inaccessible or symlinked",
        )?;
        let rel = path.strip_prefix(&self.authorized_root).map_err(|_| {
            LyraBooksError::new(
                ErrorCode::InvalidOutputDir,
                "Path is outside authorized output root",
            )
        })?;
        let mut cur = self.authorized_root.clone();
        for comp in rel.components() {
            if let Component::Normal(name) = comp {
                cur.push(name);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            return Err(LyraBooksError::new(
                                ErrorCode::InvalidOutputDir,
                                "Path traverses a symlink or non-directory component",
                            ));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        fs::create_dir(&cur).map_err(|err| {
                            LyraBooksError::new(
                                ErrorCode::InvalidOutputDir,
                                format!("Cannot create directory component: {err}"),
                            )
                        })?;
                    }
                    Err(_) => {
                        return Err(LyraBooksError::new(
                            ErrorCode::InvalidOutputDir,
                            "Path traverses a symlink or non-directory component",
                        ));
                    }
                }
                self.ensure_real_dir(&cur, "Path traverses a symlink or non-directory component")?;
            }
        }
        Ok(())
    }
}

fn book_folder_slug(book_id: &str, title: &str, authors: &[String]) -> String {
    let folder_title = if !title.trim().is_empty() {
        title.trim().to_owned()
    } else if let Some(first_author) = authors.first().filter(|a| !a.trim().is_empty()) {
        format!("Book by {}", first_author.trim())
    } else {
        book_id.to_owned()
    };
    slugify(&folder_title)
}

fn parse_staged_book_parts(
    norm_out: &Path,
    norm_staged: &Path,
) -> LyraBooksResult<(String, String)> {
    let rel = norm_staged.strip_prefix(norm_out).map_err(|_| {
        LyraBooksError::new(
            ErrorCode::PathOutsideOutputDir,
            "Staged book directory is outside output directory",
        )
    })?;

    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    if parts.len() != 3 || parts[0] != STAGING_DIRNAME {
        return Err(LyraBooksError::new(
            ErrorCode::InvalidOutputDir,
            "Staged book directory must be <output_dir>/.lyrabooks-staging/<job>/<book>",
        ));
    }
    let job_name = parts[1].clone();
    let book_name = parts[2].clone();
    validate_simple_name(&job_name, "staging job")?;
    validate_simple_name(&book_name, "staged book")?;
    Ok((job_name, book_name))
}

fn validate_simple_name(name: &str, label: &str) -> LyraBooksResult<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(LyraBooksError::new(
            ErrorCode::InvalidOutputDir,
            format!("Invalid {label} directory component"),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn mkdir_unique(parent_fd: impl AsFd, base: &str) -> LyraBooksResult<String> {
    let mut candidate = base.to_owned();
    let mut counter = 2usize;
    loop {
        match mkdirat(&parent_fd, &candidate, DIR_MODE) {
            Ok(()) => return Ok(candidate),
            Err(rustix::io::Errno::EXIST) => {
                candidate = format!("{base}-{counter}");
                counter += 1;
            }
            Err(e) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Failed to create directory '{candidate}': {e}"),
                ));
            }
        }
    }
}

#[cfg(not(unix))]
fn mkdir_unique_path(parent_dir: &Path, base: &str) -> LyraBooksResult<String> {
    let mut candidate = base.to_owned();
    let mut counter = 2usize;
    loop {
        match fs::create_dir(parent_dir.join(&candidate)) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                candidate = format!("{base}-{counter}");
                counter += 1;
            }
            Err(e) => {
                return Err(LyraBooksError::new(
                    ErrorCode::InvalidOutputDir,
                    format!("Failed to create directory '{candidate}': {e}"),
                ));
            }
        }
    }
}

#[cfg(unix)]
fn remove_dir_recursive_fd(parent_fd: impl AsFd, name: &std::ffi::OsStr) -> std::io::Result<()> {
    let dir_fd = openat(&parent_fd, name, DIR_FLAGS, Mode::empty())?;
    let mut dir = Dir::read_from(&dir_fd)?;
    let mut subdirs: Vec<OsString> = Vec::new();
    let mut files: Vec<OsString> = Vec::new();

    for entry_res in &mut dir {
        let entry = entry_res?;
        let cname = entry.file_name().to_bytes();
        if cname == b"." || cname == b".." {
            continue;
        }
        let os_name = OsString::from_vec(cname.to_vec());
        let kind = match entry.file_type() {
            FileType::Unknown => FileType::from_raw_mode(
                statat(&dir_fd, &os_name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode,
            ),
            kind => kind,
        };
        if kind == FileType::Directory {
            subdirs.push(os_name);
        } else {
            files.push(os_name);
        }
    }
    drop(dir);

    for f in files {
        unlinkat(&dir_fd, &f, AtFlags::empty())?;
    }
    for sub in subdirs {
        remove_dir_recursive_fd(&dir_fd, &sub)?;
    }
    drop(dir_fd);
    unlinkat(&parent_fd, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

#[cfg(not(unix))]
fn remove_dir_recursive_no_follow(dir: &Path) -> std::io::Result<()> {
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();

    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            // Never recurse into symlinks or junctions; unlink the link itself.
            if fs::remove_file(&path).is_err() {
                fs::remove_dir(&path)?;
            }
        } else if meta.file_type().is_dir() {
            subdirs.push(path);
        } else {
            files.push(path);
        }
    }

    for f in files {
        fs::remove_file(f)?;
    }
    for sub in subdirs {
        remove_dir_recursive_no_follow(&sub)?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn validates_output_dir_and_rejects_escape() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("out");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let guard = OutputGuard::new(&root).unwrap();
        let sub = guard
            .validate_output_dir(&root.join("nested/books"))
            .unwrap();
        assert!(sub.starts_with(guard.authorized_root()));

        let err = guard.validate_output_dir(&outside).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidOutputDir);
    }

    #[test]
    fn staging_atomic_publish_collision_and_cleanup() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("out");
        let guard = OutputGuard::new(&root).unwrap();
        let out_dir = guard.validate_output_dir(&root).unwrap();

        // First publication
        let staging1 = guard.create_staging_dir(&out_dir, "job1").unwrap();
        let staged_book1 = staging1.join("rust-book");
        fs::create_dir_all(staged_book1.join("OEBPS")).unwrap();
        fs::write(staged_book1.join("OEBPS/hello.txt"), b"v1").unwrap();
        let pub1 = guard.publish_staged_dir(&staged_book1, &out_dir).unwrap();
        assert_eq!(pub1.file_name().unwrap(), "rust-book");
        assert!(pub1.join("OEBPS/hello.txt").exists());
        guard.cleanup_staging_dir(&staging1).unwrap();
        assert!(!staging1.exists());

        // Second publication collides -> becomes rust-book-2
        let staging2 = guard.create_staging_dir(&out_dir, "job2").unwrap();
        let staged_book2 = staging2.join("rust-book");
        fs::create_dir_all(staged_book2.join("OEBPS")).unwrap();
        fs::write(staged_book2.join("OEBPS/hello.txt"), b"v2").unwrap();
        let pub2 = guard.publish_staged_dir(&staged_book2, &out_dir).unwrap();
        assert_eq!(pub2.file_name().unwrap(), "rust-book-2");
        assert_eq!(fs::read(pub1.join("OEBPS/hello.txt")).unwrap(), b"v1");
        assert_eq!(fs::read(pub2.join("OEBPS/hello.txt")).unwrap(), b"v2");
        guard.cleanup_staging_dir(&staging2).unwrap();
    }

    #[test]
    fn rejects_traversal_and_containment_escapes_portably() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("out");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        fs::write(root.join("allowed.epub"), b"epub").unwrap();

        let guard = OutputGuard::new(&root).unwrap();

        // Lexical `..` escape in validate_output_dir
        let trav_err = guard
            .validate_output_dir(&root.join("../outside"))
            .unwrap_err();
        assert_eq!(trav_err.code, ErrorCode::InvalidOutputDir);

        // Invalid job_id / staging path rejections
        for bad_job in [".", "..", "a/b", "a\\b", "a\0b", ""] {
            assert_eq!(
                guard.create_staging_dir(&root, bad_job).unwrap_err().code,
                ErrorCode::InvalidOutputDir
            );
        }

        // publish_staged_dir outside output_dir
        let pub_err = guard
            .publish_staged_dir(&outside.join("book"), &root)
            .unwrap_err();
        assert_eq!(pub_err.code, ErrorCode::PathOutsideOutputDir);

        // cleanup_staging_dir outside authorized root & non-staging path
        let clean_out_err = guard
            .cleanup_staging_dir(&outside.join(STAGING_DIRNAME).join("job1"))
            .unwrap_err();
        assert_eq!(clean_out_err.code, ErrorCode::PathOutsideOutputDir);
        let clean_non_staging = guard
            .cleanup_staging_dir(&root.join("not-staging"))
            .unwrap_err();
        assert_eq!(clean_non_staging.code, ErrorCode::InvalidOutputDir);

        // Idempotent cleanup when staging dir doesn't exist
        guard
            .cleanup_staging_dir(&root.join(STAGING_DIRNAME).join("missing-job"))
            .unwrap();

        // validate_reveal_path containment and traversal
        let revealed = guard
            .validate_reveal_path(&root.join("allowed.epub"))
            .unwrap();
        assert!(revealed.starts_with(guard.authorized_root()));
        assert_eq!(
            guard.validate_reveal_path(Path::new("")).unwrap_err().code,
            ErrorCode::PathRequired
        );
        assert_eq!(
            guard
                .validate_reveal_path(&root.join("../outside/secret.txt"))
                .unwrap_err()
                .code,
            ErrorCode::PathOutsideOutputDir
        );
        assert_eq!(
            guard
                .validate_reveal_path(&root.join("missing.epub"))
                .unwrap_err()
                .code,
            ErrorCode::PathNotFound
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_in_staging_and_reveal() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("out");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();

        let guard = OutputGuard::new(&root).unwrap();
        symlink(&outside, root.join("escape")).unwrap();

        let err = guard
            .validate_output_dir(&root.join("escape/sub"))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidOutputDir);

        let rev_err = guard
            .validate_reveal_path(&root.join("escape/secret.txt"))
            .unwrap_err();
        assert_eq!(rev_err.code, ErrorCode::PathOutsideOutputDir);

        symlink(&outside, root.join(STAGING_DIRNAME)).unwrap();
        let st_err = guard.create_staging_dir(&root, "jobx").unwrap_err();
        assert_eq!(st_err.code, ErrorCode::InvalidOutputDir);
    }

    #[cfg(unix)]
    #[test]
    fn handles_symlinked_parent_above_authorized_root() {
        let tmp = TempDir::new().unwrap();
        let real_parent = tmp.path().join("private_var");
        let alias_parent = tmp.path().join("var_alias");
        fs::create_dir_all(&real_parent).unwrap();
        symlink(&real_parent, &alias_parent).unwrap();

        let root_via_alias = alias_parent.join("out");
        let outside_via_alias = alias_parent.join("outside");
        fs::create_dir_all(&root_via_alias).unwrap();
        fs::create_dir_all(&outside_via_alias).unwrap();

        let guard = OutputGuard::new(&root_via_alias).unwrap();
        let sub = guard
            .validate_output_dir(&root_via_alias.join("nested/books"))
            .unwrap();
        assert!(sub.starts_with(guard.authorized_root()));

        let staging = guard.create_staging_dir(&root_via_alias, "job1").unwrap();
        let staged_book = staging.join("rust-book");
        fs::create_dir_all(&staged_book).unwrap();
        fs::write(staged_book.join("book.epub"), b"ok").unwrap();
        let published = guard
            .publish_staged_dir(&staged_book, &root_via_alias)
            .unwrap();
        assert!(published.join("book.epub").exists());
        guard.cleanup_staging_dir(&staging).unwrap();

        let pub_err = guard
            .publish_staged_dir(&outside_via_alias.join("book"), &root_via_alias)
            .unwrap_err();
        assert_eq!(pub_err.code, ErrorCode::PathOutsideOutputDir);
    }

    #[cfg(unix)]
    #[test]
    fn cleans_staging_subdirectories_twice_without_lossy_conversion() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("out");
        let guard = OutputGuard::new(&root).unwrap();
        let staging = guard.create_staging_dir(&root, "case1").unwrap();
        // APFS rejects invalid UTF-8 at creation. Exercise Unicode cleanup there too.
        fs::create_dir(staging.join("capítulo-日本語")).unwrap();
        #[cfg(not(target_os = "macos"))]
        fs::create_dir(staging.join(OsString::from_vec(vec![0xff]))).unwrap();
        guard.cleanup_staging_dir(&staging).unwrap();
        assert!(!staging.exists());
        guard.cleanup_staging_dir(&staging).unwrap();
    }
}
