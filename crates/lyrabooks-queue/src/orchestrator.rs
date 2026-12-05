//! Book download orchestrator wiring `lyrabooks-api`, `lyrabooks-export`, and `OutputGuard`.

use lyrabooks_api::{ChaptersService, OreillyClient};
use lyrabooks_core::{
    ChapterInfo, DownloadFormat, ErrorCode, JobProgressUpdate, JobStatus, LyraBooksConfig,
    LyraBooksError, LyraBooksResult, NewDownloadJob, OutputGuard, validate_book_id,
};
use lyrabooks_export::{EpubGenerator, HtmlProcessor, PdfGenerator, resolve_contained_path};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Callback invoked whenever orchestration advances to a new progress snapshot.
pub type ProgressCallback = Arc<dyn Fn(JobProgressUpdate) + Send + Sync>;

/// Hook invoked right before publishing the staged directory (`finalizing`).
/// Returning `Ok(false)` indicates a user cancellation raced ahead of finalizing.
pub type FinalizingHook = Arc<dyn Fn() -> LyraBooksResult<bool> + Send + Sync>;

/// Reason an in-flight download stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStopReason {
    UserCancelled,
    Shutdown,
}

/// Cooperative stop signal distinguishing user cancellation from graceful shutdown.
#[derive(Debug, Clone, Default)]
pub struct StopSignal {
    user_cancelled: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl StopSignal {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Signal an explicit user cancellation (persists `cancelled`).
    pub fn trigger_user_cancel(&self) {
        self.user_cancelled.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Signal graceful application shutdown (leaves job resumable on restart).
    pub fn trigger_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    #[must_use]
    pub fn is_user_cancelled(&self) -> bool {
        self.user_cancelled.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    /// Returns `UserCancelled` with priority over `Shutdown` if both were triggered.
    #[must_use]
    pub fn stop_reason(&self) -> Option<DownloadStopReason> {
        if self.is_user_cancelled() {
            Some(DownloadStopReason::UserCancelled)
        } else if self.is_shutdown() {
            Some(DownloadStopReason::Shutdown)
        } else {
            None
        }
    }

    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stop_reason().is_some()
    }

    /// Wait asynchronously until either user cancellation or shutdown is signalled.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_stopped() {
                return;
            }
            notified.await;
        }
    }
}

/// Input parameters for a single orchestrated book download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRequest {
    pub job_id: String,
    pub book_id: String,
    pub formats: Vec<DownloadFormat>,
    pub selected_chapters: Option<Vec<usize>>,
    pub output_dir: PathBuf,
    pub skip_images: bool,
}

impl DownloadRequest {
    #[must_use]
    pub fn new(
        job_id: impl Into<String>,
        book_id: impl Into<String>,
        formats: Vec<DownloadFormat>,
        selected_chapters: Option<Vec<usize>>,
        output_dir: impl Into<PathBuf>,
        skip_images: bool,
    ) -> Self {
        Self {
            job_id: job_id.into(),
            book_id: book_id.into(),
            formats,
            selected_chapters,
            output_dir: output_dir.into(),
            skip_images,
        }
    }
}

impl From<&NewDownloadJob> for DownloadRequest {
    fn from(job: &NewDownloadJob) -> Self {
        Self {
            job_id: job.job_id.clone(),
            book_id: job.book_id.clone(),
            formats: job.formats.clone(),
            selected_chapters: job.selected_chapters.clone(),
            output_dir: job.output_dir.clone(),
            skip_images: job.skip_images,
        }
    }
}

/// Final published outputs returned when [`DownloadOrchestrator::download`] succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadOutcome {
    pub book_id: String,
    pub title: String,
    pub output_dir: PathBuf,
    pub epub_path: Option<PathBuf>,
    pub pdf_paths: Vec<PathBuf>,
    pub chapters_count: usize,
}

struct StagedArtifacts {
    book_dir: PathBuf,
    title: String,
    epub_rel: Option<PathBuf>,
    pdf_rels: Vec<PathBuf>,
    chapters_count: usize,
}

/// Coordinates metadata/chapter/asset fetching, HTML sanitization, EPUB 3 + Typst PDF
/// generation inside an isolated staging directory, and atomic publication.
#[derive(Debug, Clone)]
pub struct DownloadOrchestrator {
    client: Arc<OreillyClient>,
    output_guard: Arc<OutputGuard>,
    config: LyraBooksConfig,
    html_processor: HtmlProcessor,
    epub_generator: EpubGenerator,
    pdf_generator: PdfGenerator,
}

impl DownloadOrchestrator {
    #[must_use]
    pub fn new(
        client: Arc<OreillyClient>,
        output_guard: Arc<OutputGuard>,
        config: LyraBooksConfig,
    ) -> Self {
        Self {
            client,
            output_guard,
            config,
            html_processor: HtmlProcessor::new(),
            epub_generator: EpubGenerator::new(),
            pdf_generator: PdfGenerator::new(),
        }
    }

    #[must_use]
    pub fn client(&self) -> &Arc<OreillyClient> {
        &self.client
    }

    #[must_use]
    pub fn output_guard(&self) -> &Arc<OutputGuard> {
        &self.output_guard
    }

    #[must_use]
    pub fn config(&self) -> &LyraBooksConfig {
        &self.config
    }

    /// Validate `book_id`, `formats`, `selected_chapters` compatibility, and `output_dir`
    /// containment before queuing or performing network work.
    pub fn validate_request(
        &self,
        book_id: &str,
        formats: &[DownloadFormat],
        selected_chapters: Option<&[usize]>,
        output_dir: &Path,
    ) -> LyraBooksResult<(String, Vec<DownloadFormat>, PathBuf)> {
        let validated_book_id = validate_book_id(book_id)?;
        if formats.is_empty() {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidFormat,
                "At least one download format is required",
            ));
        }

        let mut deduped = Vec::with_capacity(formats.len());
        let mut seen = HashSet::with_capacity(formats.len());
        for &fmt in formats {
            if seen.insert(fmt) {
                deduped.push(fmt);
            }
        }

        if selected_chapters.is_some_and(|ch| !ch.is_empty()) {
            for &fmt in &deduped {
                if !fmt.supports_chapter_selection() {
                    return Err(LyraBooksError::new(
                        ErrorCode::ChaptersNotSupportedForFormat,
                        format!("Chapter selection is not supported for format '{}'", fmt),
                    ));
                }
            }
        }

        let validated_output_dir = self.output_guard.validate_output_dir(output_dir)?;
        Ok((validated_book_id, deduped, validated_output_dir))
    }

    /// Execute the complete download and export pipeline for `req`.
    pub async fn download(
        &self,
        req: &DownloadRequest,
        stop: &StopSignal,
        on_progress: Option<ProgressCallback>,
        on_finalizing: Option<FinalizingHook>,
    ) -> LyraBooksResult<DownloadOutcome> {
        let (book_id, formats, validated_output_dir) = self.validate_request(
            &req.book_id,
            &req.formats,
            req.selected_chapters.as_deref(),
            &req.output_dir,
        )?;

        ensure_not_stopped(stop)?;
        emit_progress(
            on_progress.as_ref(),
            JobProgressUpdate {
                status: JobStatus::Starting,
                percentage: 0,
                ..Default::default()
            },
        );

        // Pre-check JWT expiration if orm-jwt exists without an active refresh cookie.
        if let Some(jwt) = self.client.auth.jwt_status()
            && !jwt.valid
            && !self.client.http.has_refresh_cookie()
        {
            return Err(LyraBooksError::session_rejected(
                "The session has expired. Copy fresh cookies from your browser and save them again.",
            ));
        }

        let staging_slot: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let blocking_slot: Arc<Mutex<Option<JoinHandle<()>>>> = Arc::new(Mutex::new(None));
        let overall_timeout = Duration::from_secs(self.config.http.request_timeout_seconds.max(1));

        let pipeline_fut = self.run_staged_pipeline(
            req,
            &book_id,
            &formats,
            &validated_output_dir,
            stop,
            on_progress.as_ref(),
            &staging_slot,
            &blocking_slot,
        );

        let staged_res = tokio::select! {
            biased;
            () = stop.cancelled() => {
                Err(stop_to_error(stop.stop_reason().unwrap_or(DownloadStopReason::Shutdown)))
            }
            timed = tokio::time::timeout(overall_timeout, pipeline_fut) => {
                match timed {
                    Ok(inner) => inner,
                    Err(_elapsed) => Err(LyraBooksError::timeout(format!(
                        "Download did not finish within {} seconds. Large books may need a higher REQUEST_TIMEOUT_SECONDS.",
                        overall_timeout.as_secs()
                    ))),
                }
            }
        };

        // Ensure any spawned blocking export step finishes touching staging files before
        // we publish or clean up the staging directory.
        let pending_blocking = blocking_slot.lock().take();
        if let Some(handle) = pending_blocking {
            let _ = handle.await;
        }

        let staged = match staged_res {
            Ok(s) => s,
            Err(err) => {
                self.cleanup_staging_slot(&staging_slot);
                return Err(err);
            }
        };

        // Final check before entering the atomic publication point of no return.
        if let Some(reason) = stop.stop_reason() {
            self.cleanup_staging_slot(&staging_slot);
            return Err(stop_to_error(reason));
        }

        emit_progress(
            on_progress.as_ref(),
            JobProgressUpdate {
                status: JobStatus::Finalizing,
                percentage: 99,
                ..Default::default()
            },
        );

        if let Some(ref hook) = on_finalizing {
            match hook() {
                Ok(true) => {}
                Ok(false) => {
                    self.cleanup_staging_slot(&staging_slot);
                    return Err(LyraBooksError::cancelled("Download cancelled by user"));
                }
                Err(err) => {
                    self.cleanup_staging_slot(&staging_slot);
                    return Err(err);
                }
            }
        }

        if let Some(reason) = stop.stop_reason() {
            self.cleanup_staging_slot(&staging_slot);
            return Err(stop_to_error(reason));
        }

        let published_dir = match self
            .output_guard
            .publish_staged_dir(&staged.book_dir, &validated_output_dir)
        {
            Ok(dir) => dir,
            Err(err) => {
                self.cleanup_staging_slot(&staging_slot);
                return Err(err);
            }
        };

        // Publication is the commit point; failure to delete the private staging wrapper
        // must not fail an already-published download.
        self.cleanup_staging_slot(&staging_slot);

        let epub_path = staged.epub_rel.map(|rel| published_dir.join(rel));
        let pdf_paths = staged
            .pdf_rels
            .into_iter()
            .map(|rel| published_dir.join(rel))
            .collect();

        Ok(DownloadOutcome {
            book_id,
            title: staged.title,
            output_dir: published_dir,
            epub_path,
            pdf_paths,
            chapters_count: staged.chapters_count,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_staged_pipeline(
        &self,
        req: &DownloadRequest,
        book_id: &str,
        formats: &[DownloadFormat],
        validated_output_dir: &Path,
        stop: &StopSignal,
        on_progress: Option<&ProgressCallback>,
        staging_slot: &Arc<Mutex<Option<PathBuf>>>,
        blocking_slot: &Arc<Mutex<Option<JoinHandle<()>>>>,
    ) -> LyraBooksResult<StagedArtifacts> {
        ensure_not_stopped(stop)?;
        emit_progress(
            on_progress,
            JobProgressUpdate {
                status: JobStatus::FetchingMetadata,
                percentage: 5,
                ..Default::default()
            },
        );
        let book_info = self.client.books.get_metadata(book_id).await?;
        ensure_not_stopped(stop)?;

        emit_progress(
            on_progress,
            JobProgressUpdate {
                status: JobStatus::FetchingChapters,
                percentage: 10,
                ..Default::default()
            },
        );
        let (chapters_res, toc_res) = tokio::join!(
            self.client
                .chapters
                .fetch_list(book_id, book_info.chapters_url.as_deref()),
            self.client
                .chapters
                .fetch_toc(book_id, book_info.table_of_contents_url.as_deref())
        );
        let raw_chapters = chapters_res?;
        let toc = match toc_res {
            Ok(nodes) => nodes,
            Err(err) if is_fatal_upstream_error(&err) => return Err(err),
            Err(err) => {
                tracing::debug!(error = %err, "TOC unavailable; preserving raw chapter order");
                Vec::new()
            }
        };
        let all_chapters = ChaptersService::reorder_by_toc(raw_chapters, &toc);
        ensure_not_stopped(stop)?;

        let chapters = apply_selected_chapters(all_chapters, req.selected_chapters.as_deref())?;

        // Create isolated staging directory <output_dir>/.lyrabooks-staging/<job_id>/<book_slug>/OEBPS/{Images,Styles}
        let staging_dir = self
            .output_guard
            .create_staging_dir(validated_output_dir, &req.job_id)?;
        *staging_slot.lock() = Some(staging_dir.clone());

        let book_dir = self.output_guard.create_book_dir(
            &staging_dir,
            book_id,
            &book_info.title,
            &book_info.authors,
        )?;
        let oebps = book_dir.join("OEBPS");
        let images_dir = oebps.join("Images");
        let styles_dir = oebps.join("Styles");
        tokio::fs::create_dir_all(&images_dir).await?;
        tokio::fs::create_dir_all(&styles_dir).await?;

        let stop_check_flag = stop.clone();
        let cancel_check = move || stop_check_flag.is_stopped();

        // Phase 3: Cover image
        let mut cover_image_name: Option<String> = None;
        if !req.skip_images {
            emit_progress(
                on_progress,
                JobProgressUpdate {
                    status: JobStatus::DownloadingCover,
                    percentage: 12,
                    ..Default::default()
                },
            );
            ensure_not_stopped(stop)?;
            if let Some(ref cover_url) = book_info.cover_url {
                let cover_target = images_dir.join("cover");
                match self
                    .client
                    .assets
                    .download_image(cover_url, &cover_target, Some(&cancel_check))
                    .await
                {
                    Ok(Some(saved_path)) => {
                        cover_image_name = saved_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(str::to_owned);
                    }
                    Ok(None) => {}
                    Err(err) if is_fatal_upstream_error(&err) => return Err(err),
                    Err(err) => {
                        tracing::warn!(error = %err, "Failed to download cover; continuing without cover");
                    }
                }
            }
        }

        // Phase 4: Process chapters
        let mut all_css_urls: Vec<String> = Vec::new();
        let mut seen_css: HashSet<String> = HashSet::new();
        let mut all_image_urls: Vec<String> = Vec::new();
        let mut seen_images: HashSet<String> = HashSet::new();
        let total_chapters = chapters.len();
        let mut chapters_count = 0usize;
        let mut chapter_times: Vec<f64> = Vec::new();

        for (i, ch) in chapters.iter().enumerate() {
            ensure_not_stopped(stop)?;
            let chapter_started = Instant::now();

            let pct = (i * 65)
                .checked_div(total_chapters)
                .map_or(15, |p| 15 + p.min(65) as u8);
            let eta_seconds = if chapter_times.is_empty() {
                None
            } else {
                let tail = &chapter_times[chapter_times.len().saturating_sub(5)..];
                let avg = tail.iter().sum::<f64>() / tail.len() as f64;
                let remaining = total_chapters.saturating_sub(i) as f64;
                Some((avg * remaining).round().max(0.0) as u64)
            };

            emit_progress(
                on_progress,
                JobProgressUpdate {
                    status: JobStatus::ProcessingChapters,
                    percentage: pct,
                    message: String::new(),
                    eta_seconds,
                    current_chapter: i + 1,
                    total_chapters,
                    chapter_title: ch.title.clone(),
                },
            );

            let rel_xhtml = chapter_xhtml_rel(&ch.filename);
            let file_path = resolve_contained_path(&oebps, &rel_xhtml)?;
            let depth = rel_xhtml.matches('/').count();
            let path_prefix = "../".repeat(depth);

            let raw_html = self
                .client
                .assets
                .download_chapter(&ch.content_url, Some(&cancel_check))
                .await?;
            ensure_not_stopped(stop)?;

            let processed =
                self.html_processor
                    .process(&raw_html, book_id, req.skip_images, &path_prefix);

            for css_url in &ch.stylesheets {
                if seen_css.insert(css_url.clone()) {
                    all_css_urls.push(css_url.clone());
                }
            }
            for img_url in &ch.images {
                if seen_images.insert(img_url.clone()) {
                    all_image_urls.push(img_url.clone());
                }
            }
            for img_url in &processed.images {
                if (img_url.starts_with("http://")
                    || img_url.starts_with("https://")
                    || img_url.starts_with('/'))
                    && seen_images.insert(img_url.clone())
                {
                    all_image_urls.push(img_url.clone());
                }
            }

            let css_refs: Vec<String> = (0..all_css_urls.len())
                .map(|j| format!("{path_prefix}Styles/Style{j:02}.css"))
                .collect();
            let xhtml = self.html_processor.wrap_xhtml(
                &processed.content,
                &css_refs,
                &ch.title,
                &book_info.language,
            );

            if let Some(parent) = file_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::write(&file_path, xhtml).await?;

            chapters_count += 1;
            chapter_times.push(chapter_started.elapsed().as_secs_f64());
        }

        // Phase 5: Download assets
        emit_progress(
            on_progress,
            JobProgressUpdate {
                status: JobStatus::DownloadingAssets,
                percentage: 80,
                ..Default::default()
            },
        );
        ensure_not_stopped(stop)?;

        let base_url = self.client.http.base_url().trim_end_matches('/');
        let mut image_list = Vec::with_capacity(all_image_urls.len());
        let mut dedup_resolved_images = HashSet::with_capacity(all_image_urls.len());
        for img_url in all_image_urls {
            let resolved = if img_url.starts_with('/') {
                format!("{base_url}{img_url}")
            } else {
                img_url
            };
            if dedup_resolved_images.insert(resolved.clone()) {
                image_list.push(resolved);
            }
        }

        let effective_images = if req.skip_images { 0 } else { image_list.len() };
        let total_assets = all_css_urls.len() + effective_images;
        if total_assets > self.config.http.max_assets_per_book {
            return Err(LyraBooksError::new(
                ErrorCode::DownloadFailed,
                format!(
                    "Book references {total_assets} assets; configured limit is {}",
                    self.config.http.max_assets_per_book
                ),
            ));
        }

        let css_count = all_css_urls.len();
        let cb_css = on_progress.cloned();
        let css_progress = move |completed: usize, _total: usize| {
            if let Some(p) = (completed * 10).checked_div(total_assets) {
                let pct = 80 + p.min(10) as u8;
                emit_progress(
                    cb_css.as_ref(),
                    JobProgressUpdate {
                        status: JobStatus::DownloadingAssets,
                        percentage: pct,
                        message: format!("{pct:2}% - Downloading CSS ({completed}/{css_count})"),
                        ..Default::default()
                    },
                );
            }
        };

        self.client
            .assets
            .download_all_css(
                &all_css_urls,
                &oebps,
                Some(&cancel_check),
                Some(&css_progress),
            )
            .await?;

        if !req.skip_images {
            self.client
                .assets
                .download_css_assets(&all_css_urls, &oebps, Some(&cancel_check))
                .await?;
            ensure_not_stopped(stop)?;

            let processor = self.html_processor;
            let oebps_for_inline = oebps.clone();
            run_tracked_blocking(blocking_slot, move || {
                processor.inline_css_content_images(&oebps_for_inline)
            })
            .await?;
            ensure_not_stopped(stop)?;

            let img_count = image_list.len();
            let cb_img = on_progress.cloned();
            let img_progress = move |completed: usize, _total: usize| {
                if let Some(p) = ((css_count + completed) * 10).checked_div(total_assets) {
                    let pct = 80 + p.min(10) as u8;
                    emit_progress(
                        cb_img.as_ref(),
                        JobProgressUpdate {
                            status: JobStatus::DownloadingAssets,
                            percentage: pct,
                            message: format!(
                                "{pct:2}% - Downloading images ({completed}/{img_count})"
                            ),
                            ..Default::default()
                        },
                    );
                }
            };

            self.client
                .assets
                .download_all_images(
                    &image_list,
                    &oebps,
                    Some(&cancel_check),
                    Some(&img_progress),
                )
                .await?;
        }

        ensure_not_stopped(stop)?;

        // Phase 6: Generate EPUB / PDF exports inside staging
        let mut epub_path: Option<PathBuf> = None;
        if formats.contains(&DownloadFormat::Epub) {
            ensure_not_stopped(stop)?;
            emit_progress(
                on_progress,
                JobProgressUpdate {
                    status: JobStatus::GeneratingEpub,
                    percentage: 90,
                    ..Default::default()
                },
            );
            let epub_gen = self.epub_generator;
            let book_c = book_info.clone();
            let chapters_c = chapters.clone();
            let toc_c = toc.clone();
            let book_dir_c = book_dir.clone();
            let css_c = all_css_urls.clone();
            let cover_c = cover_image_name.clone();
            let generated = run_tracked_blocking(blocking_slot, move || {
                epub_gen.generate(
                    &book_c,
                    &chapters_c,
                    &toc_c,
                    &book_dir_c,
                    &css_c,
                    cover_c.as_deref(),
                )
            })
            .await?;
            epub_path = Some(generated);
            ensure_not_stopped(stop)?;
        }

        let mut pdf_paths: Vec<PathBuf> = Vec::new();
        if formats.contains(&DownloadFormat::Pdf) || formats.contains(&DownloadFormat::PdfChapters)
        {
            ensure_not_stopped(stop)?;
            let pdf_status = if formats.contains(&DownloadFormat::PdfChapters) {
                JobStatus::GeneratingPdfChapters
            } else {
                JobStatus::GeneratingPdf
            };
            emit_progress(
                on_progress,
                JobProgressUpdate {
                    status: pdf_status,
                    percentage: 95,
                    ..Default::default()
                },
            );

            let pdf_gen = self.pdf_generator;
            let formats_c = formats.to_vec();
            let book_c = book_info.clone();
            let chapters_c = chapters.clone();
            let toc_c = toc.clone();
            let book_dir_c = book_dir.clone();
            let css_c = all_css_urls.clone();
            let cover_c = cover_image_name.clone();
            let pdf_out = run_tracked_blocking(blocking_slot, move || {
                pdf_gen.generate_for_formats(
                    &formats_c,
                    &book_c,
                    &chapters_c,
                    &toc_c,
                    &book_dir_c,
                    &css_c,
                    cover_c.as_deref(),
                )
            })
            .await?;
            if let Some(single) = pdf_out.single_pdf {
                pdf_paths.push(single);
            }
            pdf_paths.extend(pdf_out.chapter_pdfs);
            ensure_not_stopped(stop)?;
        }

        let epub_gen = self.epub_generator;
        let book_dir_cleanup = book_dir.clone();
        run_tracked_blocking(blocking_slot, move || {
            epub_gen.cleanup_intermediate(&book_dir_cleanup)
        })
        .await?;

        // Verify all produced artifact paths remain strictly inside staged `book_dir`.
        let canonical_book_dir = tokio::fs::canonicalize(&book_dir).await?;
        let epub_rel = match epub_path {
            Some(ref p) => Some(relative_under_book_dir(&canonical_book_dir, p)?),
            None => None,
        };
        let mut pdf_rels = Vec::with_capacity(pdf_paths.len());
        for p in &pdf_paths {
            pdf_rels.push(relative_under_book_dir(&canonical_book_dir, p)?);
        }

        Ok(StagedArtifacts {
            book_dir,
            title: book_info.title,
            epub_rel,
            pdf_rels,
            chapters_count,
        })
    }

    fn cleanup_staging_slot(&self, staging_slot: &Arc<Mutex<Option<PathBuf>>>) {
        let dir = staging_slot.lock().take();
        if let Some(path) = dir
            && let Err(err) = self.output_guard.cleanup_staging_dir(&path)
        {
            tracing::warn!(error = %err, "Failed to clean up staging directory");
        }
    }
}

async fn run_tracked_blocking<T, F>(
    slot: &Arc<Mutex<Option<JoinHandle<()>>>>,
    work: F,
) -> LyraBooksResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> LyraBooksResult<T> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle = tokio::task::spawn_blocking(move || {
        let _ = tx.send(work());
    });
    *slot.lock() = Some(handle);
    let recv = rx.await;
    *slot.lock() = None;
    match recv {
        Ok(res) => res,
        Err(_) => Err(LyraBooksError::new(
            ErrorCode::DownloadWorkerError,
            "Blocking export task panicked",
        )),
    }
}

fn apply_selected_chapters(
    all_chapters: Vec<ChapterInfo>,
    selected_chapters: Option<&[usize]>,
) -> LyraBooksResult<Vec<ChapterInfo>> {
    let Some(indices) = selected_chapters.filter(|s| !s.is_empty()) else {
        return Ok(all_chapters);
    };

    let mut selected_set = HashSet::with_capacity(indices.len());
    for &idx in indices {
        if idx >= all_chapters.len() {
            return Err(LyraBooksError::bad_request(
                "Selected chapters did not match the available chapter set",
            ));
        }
        selected_set.insert(idx);
    }

    Ok(all_chapters
        .into_iter()
        .enumerate()
        .filter(|(i, _)| selected_set.contains(i))
        .map(|(_, ch)| ch)
        .collect())
}

fn relative_under_book_dir(canonical_book_dir: &Path, artifact: &Path) -> LyraBooksResult<PathBuf> {
    let canonical_artifact = std::fs::canonicalize(artifact).map_err(|e| {
        LyraBooksError::new(
            ErrorCode::DownloadFailed,
            format!("Generated output file is missing: {e}"),
        )
    })?;
    canonical_artifact
        .strip_prefix(canonical_book_dir)
        .map(Path::to_path_buf)
        .map_err(|_| {
            LyraBooksError::new(
                ErrorCode::PathOutsideOutputDir,
                "Generated output path escapes staged book directory",
            )
        })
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

fn is_fatal_upstream_error(err: &LyraBooksError) -> bool {
    matches!(
        err.code,
        ErrorCode::AuthRequired
            | ErrorCode::SessionRejected
            | ErrorCode::UpstreamBlocked
            | ErrorCode::DownloadCancelled
    )
}

fn ensure_not_stopped(stop: &StopSignal) -> LyraBooksResult<()> {
    if let Some(reason) = stop.stop_reason() {
        Err(stop_to_error(reason))
    } else {
        Ok(())
    }
}

fn stop_to_error(reason: DownloadStopReason) -> LyraBooksError {
    match reason {
        DownloadStopReason::UserCancelled => {
            LyraBooksError::cancelled("Download cancelled by user")
        }
        DownloadStopReason::Shutdown => LyraBooksError::new(
            ErrorCode::DownloadCancelled,
            "Download interrupted by shutdown",
        ),
    }
}

fn emit_progress(cb: Option<&ProgressCallback>, update: JobProgressUpdate) {
    if let Some(callback) = cb {
        callback(update);
    }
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
    fn stop_signal_prioritizes_user_cancel_over_shutdown() {
        let stop = StopSignal::new();
        assert_eq!(stop.stop_reason(), None);
        assert!(!stop.is_stopped());

        stop.trigger_shutdown();
        assert_eq!(stop.stop_reason(), Some(DownloadStopReason::Shutdown));
        assert!(stop.is_shutdown());
        assert!(!stop.is_user_cancelled());

        stop.trigger_user_cancel();
        assert_eq!(stop.stop_reason(), Some(DownloadStopReason::UserCancelled));
        assert!(stop.is_user_cancelled());
    }

    #[test]
    fn selected_chapters_validates_bounds_and_preserves_order() {
        let chapters = vec![
            mk_chapter("ch01.html", "One"),
            mk_chapter("ch02.html", "Two"),
            mk_chapter("ch03.html", "Three"),
        ];

        let filtered = apply_selected_chapters(chapters.clone(), Some(&[2, 0])).unwrap();
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].filename, "ch01.html");
        assert_eq!(filtered[1].filename, "ch03.html");

        let all = apply_selected_chapters(chapters.clone(), Some(&[])).unwrap();
        assert_eq!(all.len(), 3);

        let err = apply_selected_chapters(chapters, Some(&[3])).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn chapter_xhtml_rel_rewrites_html_extension() {
        assert_eq!(chapter_xhtml_rel("ch01.html"), "ch01.xhtml");
        assert_eq!(chapter_xhtml_rel("OEBPS/ch01.html"), "OEBPS/ch01.xhtml");
        assert_eq!(chapter_xhtml_rel("ch01.xhtml"), "ch01.xhtml");
    }
}
