//! Download queue, live progress, generated artifacts, and job history (`key("queue-card")`).

use lyrabooks_core::{DownloadJobRecord, JobStatus};
use rune::{El, ScrollSpec, col, el, row, spacer, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, Kit, Progress};

use crate::state::AppState;
use crate::theme::LyraBooksTheme;
use crate::views::card_surface;

pub fn view(s: &AppState, theme: &LyraBooksTheme, kit: &Kit) -> El {
    let mut card = card_surface(theme, kit).key("queue-card");

    let count_badge = Badge::new(s.translator.t_count("queue.count", s.jobs.len()))
        .variant(BadgeVariant::Subtle)
        .build(kit);

    let header = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(s.t("queue.title"))
                .font(kit.ty.body_medium)
                .color(theme.text_primary),
        )
        .child(count_badge)
        .child(spacer());
    card = card.child(header);

    let Some(active) = s.active_job() else {
        return card.child(
            Callout::neutral()
                .title(s.t("download.progress.empty_title"))
                .description(s.t("download.progress.empty_description"))
                .build(kit),
        );
    };

    card = card.child(active_job_panel(s, theme, kit, active));

    // Remaining recent/queued/completed jobs in persistent history list
    let others: Vec<&DownloadJobRecord> = s
        .jobs
        .iter()
        .filter(|j| j.job_id != active.job_id)
        .take(6)
        .collect();

    if !others.is_empty() {
        let mut history_col = col()
            .key("queue-history")
            .w_full()
            .max_h(110.0)
            .gap(6.0)
            .scroll(ScrollSpec::default());

        for job in others {
            history_col = history_col.child(history_row(s, theme, kit, job));
        }

        card = card.child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text(s.t("queue.history"))
                        .font(kit.ty.small_medium)
                        .color(theme.text_muted),
                )
                .child(history_col),
        );
    }

    card
}

fn active_job_panel(
    s: &AppState,
    theme: &LyraBooksTheme,
    kit: &Kit,
    job: &DownloadJobRecord,
) -> El {
    let title = job
        .title
        .clone()
        .unwrap_or_else(|| format!("Book {}", job.book_id));

    let (status_label, badge_variant) = status_badge_info(s, job.status);

    let mut panel = col()
        .key(format!("active-job-{}", job.job_id))
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(theme.surface_elevated)
        .border(1.0, theme.border_subtle);

    panel = panel.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text(title)
                    .font(kit.ty.ui_medium)
                    .color(theme.text_primary)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(Badge::new(status_label).variant(badge_variant).build(kit)),
    );

    // 4-step pipeline indicator: Queued -> Fetching Content -> Packaging -> Completed
    panel = panel.child(step_indicator(s, theme, kit, job.status));

    // Progress bar (0..100%)
    let frac = (f32::from(job.percentage.min(100))) / 100.0;
    let progress_label = status_detail_text(s, job);
    panel = panel.child(
        Progress::new(Some(frac))
            .label(progress_label)
            .show_value()
            .build(kit),
    );

    // Chapter X/Y + ETA line
    let mut meta_row = row().w_full().gap(10.0).center_y();
    if job.total_chapters > 0 {
        let ch_text = if job.chapter_title.trim().is_empty() {
            format!(
                "{} {}/{}",
                s.t("download.progress.chapter_label"),
                job.current_chapter,
                job.total_chapters
            )
        } else {
            format!(
                "{} {}/{}: {}",
                s.t("download.progress.chapter_label"),
                job.current_chapter,
                job.total_chapters,
                job.chapter_title
            )
        };
        meta_row = meta_row.child(
            text(ch_text)
                .font(kit.ty.small)
                .color(theme.text_muted)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
    } else {
        meta_row = meta_row.child(spacer());
    }

    if let Some(eta) = job.eta_seconds {
        let formatted = format_eta(eta);
        let eta_text = s
            .translator
            .t_vars("download.progress.eta", &[("time", &formatted)]);
        meta_row = meta_row.child(text(eta_text).font(kit.ty.mono).color(theme.text_faint));
    }
    panel = panel.child(meta_row);

    // Error callout if job failed
    if job.status == JobStatus::Error {
        let fallback = job.error.as_deref().unwrap_or("");
        let translated = s.translate_err(job.code.as_ref(), fallback);
        panel = panel.child(
            Callout::danger()
                .role("alert")
                .title(s.t("download.progress.error"))
                .description(translated)
                .build(kit),
        );
    }

    // Generated artifact rows (EPUB, PDFs, trace log)
    let mut artifacts: Vec<(&str, String)> = Vec::new();
    if let Some(epub) = &job.epub {
        artifacts.push((s.t("download.progress.file_types.epub"), epub.clone()));
    }
    for pdf in &job.pdf {
        artifacts.push((s.t("download.progress.file_types.pdf"), pdf.clone()));
    }
    if let Some(log) = &job.trace_log {
        artifacts.push((s.t("download.progress.file_types.log"), log.clone()));
    }

    if !artifacts.is_empty() {
        let mut files_col = col().w_full().gap(4.0).child(
            text(s.t("download.progress.files_generated"))
                .font(kit.ty.small_medium)
                .color(theme.text_muted),
        );
        for (idx, (kind_label, path)) in artifacts.into_iter().enumerate() {
            let reveal_path = path.clone();
            let copy_path = path.clone();
            files_col = files_col.child(
                row()
                    .key(format!("artifact-{idx}"))
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .gap(8.0)
                    .center_y()
                    .radius(kit.radius.sm)
                    .fill(theme.surface_card)
                    .border(1.0, theme.border_subtle)
                    .child(
                        Badge::new(kind_label)
                            .variant(BadgeVariant::Success)
                            .build(kit),
                    )
                    .child(
                        text(path)
                            .font(kit.ty.mono)
                            .color(theme.text_muted)
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    )
                    .child(
                        Button::new(s.t("download.progress.open_location"))
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Mini)
                            .on_press_tx(move |s: &mut AppState, tx| {
                                s.reveal_path(&reveal_path, tx);
                            })
                            .build(kit),
                    )
                    .child(
                        Button::new(s.t("download.progress.copy_path"))
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Mini)
                            .on_press_tx(move |s: &mut AppState, tx| {
                                s.copy_path(&copy_path, tx);
                            })
                            .build(kit),
                    ),
            );
        }
        panel = panel.child(files_col);
    }

    panel
}

fn step_indicator(s: &AppState, theme: &LyraBooksTheme, kit: &Kit, status: JobStatus) -> El {
    let active_step = match status {
        JobStatus::Queued => 0,
        JobStatus::Starting
        | JobStatus::FetchingMetadata
        | JobStatus::FetchingChapters
        | JobStatus::DownloadingCover
        | JobStatus::ProcessingChapters
        | JobStatus::DownloadingAssets => 1,
        JobStatus::GeneratingEpub
        | JobStatus::GeneratingPdf
        | JobStatus::GeneratingPdfChapters
        | JobStatus::Finalizing => 2,
        JobStatus::Completed => 3,
        JobStatus::Error | JobStatus::Cancelled => 1,
    };

    let steps = [
        s.t("download.progress.steps.queued"),
        s.t("download.progress.steps.downloading"),
        s.t("download.progress.steps.compiling"),
        s.t("download.progress.steps.done"),
    ];

    let mut row_el = row().w_full().gap(6.0).flex_wrap().center_y();
    for (idx, label) in steps.iter().enumerate() {
        let done = idx < active_step || (status == JobStatus::Completed && idx == 3);
        let current = idx == active_step && !status.is_terminal();
        let dot_color = if status == JobStatus::Error && current {
            theme.danger.icon
        } else if done {
            theme.success.icon
        } else if current {
            theme.brand_500
        } else {
            theme.border_default
        };
        let text_color = if done || current {
            theme.text_primary
        } else {
            theme.text_faint
        };
        row_el = row_el.child(
            row()
                .gap(5.0)
                .center_y()
                .child(
                    el().size(7.0, 7.0)
                        .radius(4.0)
                        .fill(dot_color)
                        .a11y_hidden(),
                )
                .child(text(*label).font(kit.ty.small).color(text_color)),
        );
    }
    row_el
}

fn history_row(s: &AppState, theme: &LyraBooksTheme, kit: &Kit, job: &DownloadJobRecord) -> El {
    let title = job
        .title
        .clone()
        .unwrap_or_else(|| format!("Book {}", job.book_id));
    let (status_label, variant) = status_badge_info(s, job.status);
    let job_id = job.job_id.clone();

    let mut r = row()
        .key(format!("job-history-{}", job.job_id))
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(theme.surface_elevated)
        .border(1.0, theme.border_subtle)
        .child(
            text(title)
                .font(kit.ty.small_medium)
                .color(theme.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(Badge::new(status_label).variant(variant).build(kit));

    if !job.status.is_terminal() {
        r = r.child(
            Button::new(s.t("queue.cancel_job"))
                .variant(ButtonVariant::Danger)
                .control_size(ControlSize::Mini)
                .on_press(move |s: &mut AppState| s.cancel_job_by_id(&job_id))
                .build(kit),
        );
    } else if let Some(first_artifact) = job.epub.clone().or_else(|| job.pdf.first().cloned()) {
        let open_target = first_artifact.clone();
        let copy_target = first_artifact;
        r = r
            .child(
                Button::new(s.t("queue.open_folder"))
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Mini)
                    .on_press_tx(move |s: &mut AppState, tx| s.reveal_path(&open_target, tx))
                    .build(kit),
            )
            .child(
                Button::new(s.t("queue.copy_path"))
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press_tx(move |s: &mut AppState, tx| s.copy_path(&copy_target, tx))
                    .build(kit),
            );
    }

    r
}

fn status_badge_info(s: &AppState, status: JobStatus) -> (&str, BadgeVariant) {
    match status {
        JobStatus::Queued => (s.t("queue.queued"), BadgeVariant::Neutral),
        JobStatus::Completed => (s.t("queue.completed"), BadgeVariant::Success),
        JobStatus::Error => (s.t("queue.failed"), BadgeVariant::Danger),
        JobStatus::Cancelled => (s.t("queue.cancelled"), BadgeVariant::Warning),
        _ => (s.t("queue.active"), BadgeVariant::Accent),
    }
}

fn status_detail_text(s: &AppState, job: &DownloadJobRecord) -> String {
    match job.status {
        JobStatus::Queued => {
            let pos = job.queue_position.unwrap_or(1).to_string();
            s.translator
                .t_vars("download.progress.queued", &[("position", &pos)])
        }
        JobStatus::Starting => s.t("queue.status.starting").to_string(),
        JobStatus::FetchingMetadata => s.t("queue.status.fetching_metadata").to_string(),
        JobStatus::FetchingChapters => s.t("queue.status.fetching_chapters").to_string(),
        JobStatus::DownloadingCover => s.t("queue.status.downloading_cover").to_string(),
        JobStatus::ProcessingChapters => s.t("queue.status.processing_chapters").to_string(),
        JobStatus::DownloadingAssets => s.t("queue.status.downloading_assets").to_string(),
        JobStatus::GeneratingEpub => s.t("queue.status.generating_epub").to_string(),
        JobStatus::GeneratingPdf => s.t("queue.status.generating_pdf").to_string(),
        JobStatus::GeneratingPdfChapters => s.t("queue.status.generating_pdf_chapters").to_string(),
        JobStatus::Finalizing => s.t("queue.status.finalizing").to_string(),
        JobStatus::Completed => s.t("download.progress.completed").to_string(),
        JobStatus::Error => s.t("download.progress.error").to_string(),
        JobStatus::Cancelled => s.t("download.progress.cancelled").to_string(),
    }
}

fn format_eta(seconds: u64) -> String {
    let mins = seconds / 60;
    let secs = seconds % 60;
    if mins > 0 {
        format!("{mins}m {secs:02}s")
    } else {
        format!("{secs}s")
    }
}
