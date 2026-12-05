//! Deterministic offline/headless scenes for visual verification (`SPEC.md` §6.4).
//!
//! All scenes operate strictly on in-memory fixture data with zero disk or network I/O.

use lyrabooks_core::{AuthStatus, DownloadFormat};
use lyrabooks_i18n::Language;

use crate::state::{AppState, ChapterPreset, MaskedCookie, fixture_books, fixture_jobs};

pub type SceneSetup = fn(&mut AppState);

pub const SCENES: &[(&str, SceneSetup)] = &[
    ("session-empty", scene_session_empty),
    ("search-results", scene_search_results),
    ("chapters-pdf", scene_chapters_pdf),
    ("queue-active", scene_queue_active),
    ("settings-open", scene_settings_open),
    ("lang-en", scene_lang_en),
    ("lang-es", scene_lang_es),
];

fn set_authenticated_fixture(s: &mut AppState) {
    s.auth_status = AuthStatus {
        valid: true,
        reason: None,
        expires_at: Some("2027-01-15T12:00:00Z".to_string()),
    };
    s.cookie_editor_open = false;
    s.cookies_count = 3;
    s.cookie_preview = vec![
        MaskedCookie {
            name: "orm-jwt".to_string(),
            masked_value: "eyJh...3f9a".to_string(),
        },
        MaskedCookie {
            name: "orm-rt".to_string(),
            masked_value: "rt_9...k21x".to_string(),
        },
        MaskedCookie {
            name: "_abck".to_string(),
            masked_value: "abck...0091".to_string(),
        },
    ];
    s.session_error = None;
}

fn populate_rust_search(s: &mut AppState) {
    s.search_input.replace_text("Rust".to_string());
    s.search_results = fixture_books();
    s.search_has_queried = true;
    s.select_book("9781098141073", s.search_results.first().cloned());
}

/// Unauthenticated state with the cookie setup card expanded.
pub fn scene_session_empty(s: &mut AppState) {
    s.set_language(Language::En);
    s.auth_status = AuthStatus {
        valid: false,
        reason: Some("not_authenticated".to_string()),
        expires_at: None,
    };
    s.cookies_count = 0;
    s.cookie_preview.clear();
    s.cookie_editor_open = true;
    s.cookies_input.clear();
    s.search_results.clear();
    s.selected_book_id = None;
    s.selected_metadata = None;
    s.chapters.clear();
    s.jobs.clear();
}

/// Authenticated collapsed session banner, populated search results for "Rust", and book selected.
pub fn scene_search_results(s: &mut AppState) {
    s.set_language(Language::En);
    set_authenticated_fixture(s);
    populate_rust_search(s);
    s.set_format(DownloadFormat::Epub);
}

/// Book detail with PDF format selected and multi-chapter subset + range controls visible.
pub fn scene_chapters_pdf(s: &mut AppState) {
    s.set_language(Language::En);
    set_authenticated_fixture(s);
    populate_rust_search(s);
    s.set_format(DownloadFormat::Pdf);
    s.chapter_range_start.replace_text("4".to_string());
    s.chapter_range_end.replace_text("8".to_string());
    s.apply_chapter_preset(ChapterPreset::CoreChapters);
}

/// Active download at 64%, queued job, and completed job with EPUB/PDF artifact rows.
pub fn scene_queue_active(s: &mut AppState) {
    s.set_language(Language::En);
    set_authenticated_fixture(s);
    populate_rust_search(s);
    s.set_format(DownloadFormat::PdfChapters);
    s.jobs = fixture_jobs();
}

/// Settings dialog open with language, theme, and output directory controls.
pub fn scene_settings_open(s: &mut AppState) {
    scene_search_results(s);
    s.open_settings();
}

/// Full UI localized in English with representative populated state.
pub fn scene_lang_en(s: &mut AppState) {
    scene_queue_active(s);
    s.set_language(Language::En);
}

/// Full UI localized in Spanish with representative populated state.
pub fn scene_lang_es(s: &mut AppState) {
    scene_queue_active(s);
    s.set_language(Language::Es);
}
