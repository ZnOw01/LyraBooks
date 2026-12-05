//! In-process headless Rune UI tests (`SPEC.md` §6.4).

use std::sync::mpsc;

use lyrabooks_core::{DownloadFormat, JobStatus};
use lyrabooks_i18n::Language;
use rune::{Env, Key, KeyEvent, Mods, Runtime, accesskit};

use crate::scenes;
use crate::state::{AppEvent, AppState};
use crate::views;

fn new_test_state() -> AppState {
    let (tx, rx) = mpsc::channel::<AppEvent>();
    AppState::new_offline(true, tx, rx)
}

fn new_test_runtime(state: AppState) -> Runtime<AppState> {
    let mut rt = Runtime::new(state, views::view, (1280.0, 820.0), Env::new(false, 2.0));
    rt.on_key = Some(crate::handle_global_key);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt
}

fn collect_a11y_strings(tree: &accesskit::TreeUpdate) -> Vec<String> {
    let mut out = Vec::new();
    for (_, node) in &tree.nodes {
        if let Some(label) = node.label() {
            out.push(label.to_string());
        }
        if let Some(val) = node.value() {
            out.push(val.to_string());
        }
        if let Some(desc) = node.description() {
            out.push(desc.to_string());
        }
    }
    out
}

fn assert_no_raw_i18n_keys(tree: &accesskit::TreeUpdate) {
    let suspicious_prefixes = [
        "app.",
        "auth.",
        "search.",
        "download.",
        "queue.",
        "settings.",
        "shortcuts.",
        "toast.",
        "common.",
        "keyboard_shortcuts.",
        "errors.",
        "loading.",
    ];
    for text in collect_a11y_strings(tree) {
        for prefix in suspicious_prefixes {
            assert!(
                !text.starts_with(prefix),
                "Raw i18n key leaked into UI accessibility tree: {text:?}"
            );
        }
    }
}

#[test]
fn expected_keys_and_semantic_a11y_tree_exist() {
    let rt = new_test_runtime(new_test_state());

    for key in [
        "app-header",
        "lang-toggle",
        "theme-toggle",
        "settings-open",
        "shortcuts-open",
        "session-card",
        "session-refresh",
        "cookies-input",
        "cookies-paste",
        "cookies-format",
        "cookies-save",
        "search-card",
        "search-input",
        "search-clear",
        "download-card",
        "queue-card",
    ] {
        assert!(
            rt.find(key).is_some(),
            "Missing expected element key: {key}"
        );
    }

    let tree = rt.accessibility_tree();
    assert!(!tree.nodes.is_empty());
    let has_button = tree
        .nodes
        .iter()
        .any(|(_, n)| n.role() == accesskit::Role::Button);
    let has_textbox = tree
        .nodes
        .iter()
        .any(|(_, n)| n.role() == accesskit::Role::TextInput);
    assert!(has_button, "Expected button roles in accessibility tree");
    assert!(has_textbox, "Expected textbox roles in accessibility tree");
    assert_no_raw_i18n_keys(&tree);
}

#[test]
fn language_toggle_switches_visible_strings_es_and_en() {
    let mut rt = new_test_runtime(new_test_state());
    assert_eq!(rt.state.translator.language(), Language::Es);

    let es_strings = collect_a11y_strings(&rt.accessibility_tree());
    assert!(
        es_strings.iter().any(|s| s == "Buscar libros"),
        "Expected Spanish 'Buscar libros' in a11y tree: {es_strings:?}"
    );
    assert!(
        es_strings.iter().any(|s| s == "Guardar cookies"),
        "Expected Spanish 'Guardar cookies'"
    );

    rt.click("lang-toggle");
    rt.settle_all();
    assert_eq!(rt.state.translator.language(), Language::En);

    let en_tree = rt.accessibility_tree();
    let en_strings = collect_a11y_strings(&en_tree);
    assert!(
        en_strings.iter().any(|s| s == "Search books"),
        "Expected English 'Search books' in a11y tree: {en_strings:?}"
    );
    assert!(
        en_strings.iter().any(|s| s == "Save cookies"),
        "Expected English 'Save cookies'"
    );
    assert_no_raw_i18n_keys(&en_tree);
}

#[test]
fn format_toggle_changes_chapter_selectability() {
    let mut state = new_test_state();
    scenes::scene_search_results(&mut state);
    let mut rt = new_test_runtime(state);

    assert_eq!(rt.state.selected_format, DownloadFormat::Epub);
    assert!(!rt.state.selected_format.supports_chapter_selection());
    let a11y = collect_a11y_strings(&rt.accessibility_tree());
    assert!(
        a11y.iter()
            .any(|s| s.contains("downloads the complete book")),
        "Expected EPUB full_book_notice when EPUB selected"
    );

    rt.click("fmt-pdf");
    rt.settle_all();
    assert_eq!(rt.state.selected_format, DownloadFormat::Pdf);
    assert!(rt.state.selected_format.supports_chapter_selection());

    let total = rt.state.chapters.len();
    assert_eq!(rt.state.selected_chapters.len(), total);

    rt.click("chapters-clear");
    rt.settle_all();
    assert!(rt.state.selected_chapters.is_empty());

    rt.click("chapters-invert");
    rt.settle_all();
    assert_eq!(rt.state.selected_chapters.len(), total);

    rt.click("chapters-clear");
    rt.click("chapters-select-all");
    rt.settle_all();
    assert_eq!(rt.state.selected_chapters.len(), total);
}

#[test]
fn queue_and_cancel_updates_ui_cleanly() {
    let mut state = new_test_state();
    scenes::scene_chapters_pdf(&mut state);
    state.jobs.clear();
    let mut rt = new_test_runtime(state);

    assert!(rt.state.jobs.is_empty());
    rt.click("download-start");
    rt.settle_all();
    assert_eq!(rt.state.jobs.len(), 1);
    assert!(rt.state.jobs[0].status.is_active());

    rt.click("download-cancel");
    rt.settle_all();
    assert_eq!(rt.state.jobs[0].status, JobStatus::Cancelled);
    assert!(!rt.state.has_active_download());

    // Queued jobs are also non-terminal and cancellable via `download-cancel`.
    rt.state.jobs[0].status = JobStatus::Queued;
    rt.state.jobs[0].cancel_requested = false;
    rt.settle_all();
    assert!(rt.state.has_active_download());
    rt.click("download-cancel");
    rt.settle_all();
    assert_eq!(rt.state.jobs[0].status, JobStatus::Cancelled);
    assert_no_raw_i18n_keys(&rt.accessibility_tree());
}

#[test]
fn settings_and_shortcuts_modals_open_and_close_with_escape() {
    let mut rt = new_test_runtime(new_test_state());
    assert!(!rt.state.settings_open);

    rt.click("settings-open");
    rt.settle_all();
    assert!(rt.state.settings_open);
    assert!(rt.find("settings-dialog").is_some());
    assert!(rt.find("settings-lang-es").is_some());
    assert!(rt.find("settings-lang-en").is_some());

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    assert!(!rt.state.settings_open);

    rt.click("shortcuts-open");
    rt.settle_all();
    assert!(rt.state.shortcuts_open);
    assert!(rt.find("shortcuts-dialog").is_some());

    rt.click("shortcuts-close");
    rt.settle_all();
    assert!(!rt.state.shortcuts_open);
}

#[test]
fn output_dir_and_preferences_stay_isolated_in_temp_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut state = new_test_state();
    state.set_output_dir(dir.path());
    assert_eq!(state.output_dir, dir.path());
}

#[test]
fn all_scenes_render_without_panics_or_raw_i18n_keys() {
    for (name, setup) in scenes::SCENES {
        let mut state = new_test_state();
        setup(&mut state);
        let rt = new_test_runtime(state);
        assert!(
            rt.find("app-header").is_some(),
            "Scene {name} missing app-header"
        );
        let tree = rt.accessibility_tree();
        assert!(
            !tree.nodes.is_empty(),
            "Scene {name} produced empty accessibility tree"
        );
        assert_no_raw_i18n_keys(&tree);
    }
}
