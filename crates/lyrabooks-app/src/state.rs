//! Application state, live backend bridge, and deterministic offline/headless fixtures.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use lyrabooks_api::OreillyClient;
use lyrabooks_core::{
    AuditLogger, AuthStatus, BookMetadata, BookSummary, CancelOutcome, ChapterInfo, CookieRecord,
    DesktopPreferences, DirectBookRef, DownloadFormat, DownloadJobRecord, ErrorCode, JobStatus,
    LyraBooksConfig, LyraBooksError, OutputGuard, SearchScope, SessionStore, ThemeMode, UiLanguage,
    normalize_cookie_records_payload, parse_oreilly_url_or_isbn,
};
use lyrabooks_i18n::{Language, Translator};
use lyrabooks_queue::DownloadQueueService;
use rune::{ColorScheme, Image, ImageCache, TextEdit, Tx, Waker, tok};
use tokio::runtime::{Builder as TokioBuilder, Runtime as TokioRuntime};

const MAX_TOASTS: usize = 3;
const TOAST_TTL_SECS: f64 = 4.5;

/// Masked representation of a stored session cookie for safe UI display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaskedCookie {
    pub name: String,
    pub masked_value: String,
}

/// Visual tone for toast notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastTone {
    Info,
    Success,
    Warning,
    Error,
}

/// Active notification shown in [`rune_kit::ToastRegion`].
#[derive(Clone, Debug)]
pub struct ToastItem {
    pub id: u64,
    pub title: String,
    pub description: Option<String>,
    pub tone: ToastTone,
    pub expires_at: f64,
}

/// Chapter selection quick presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChapterPreset {
    FirstFive,
    FirstTen,
    LastFive,
    FirstHalf,
    CoreChapters,
}

pub type ErrPair = (Option<ErrorCode>, String);
pub type AuthSavedResult = Result<(AuthStatus, Vec<MaskedCookie>, usize), ErrPair>;

/// Background work completion events dispatched into the UI loop.
#[allow(clippy::large_enum_variant)]
pub enum AppEvent {
    AuthLoaded {
        seq: u64,
        status: Result<AuthStatus, ErrPair>,
        preview: Vec<MaskedCookie>,
        cookies_count: usize,
    },
    AuthSaved {
        seq: u64,
        result: AuthSavedResult,
    },
    SearchCompleted {
        seq: u64,
        query: String,
        result: Result<Vec<BookSummary>, ErrPair>,
    },
    BookLoaded {
        seq: u64,
        book_id: String,
        metadata: Result<BookMetadata, ErrPair>,
        chapters: Result<Vec<ChapterInfo>, ErrPair>,
    },
    CoverLoaded {
        url: String,
        bytes: Option<Arc<[u8]>>,
    },
    QueueUpdated,
    QueueError {
        code: Option<ErrorCode>,
        message: String,
    },
}

/// Live filesystem, SQLite, API, and background queue handles.
///
/// Only constructed when `!rune::is_headless()`.
pub struct LiveServices {
    pub runtime: TokioRuntime,
    pub config: LyraBooksConfig,
    pub session_store: Arc<SessionStore>,
    pub client: Arc<OreillyClient>,
    pub output_guard: Arc<OutputGuard>,
    pub queue: DownloadQueueService,
}

impl LiveServices {
    fn boot(waker: Option<Waker>, tx: mpsc::Sender<AppEvent>) -> Result<Self, String> {
        let runtime = TokioBuilder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|err| format!("failed to start async runtime: {err}"))?;

        let config = LyraBooksConfig::load().map_err(|err| err.to_string())?;
        let session_store = Arc::new(
            SessionStore::open(
                &config.paths.session_db_file,
                &config.paths.cookies_file,
                &config.session,
            )
            .map_err(|err| err.to_string())?,
        );
        let client = Arc::new(
            OreillyClient::new(&config, Arc::clone(&session_store))
                .map_err(|err| err.to_string())?,
        );
        let output_guard = Arc::new(
            OutputGuard::new(config.paths.output_root.clone()).map_err(|err| err.to_string())?,
        );
        let audit = Arc::new(AuditLogger::open(&config.audit).map_err(|err| err.to_string())?);
        let queue = DownloadQueueService::start_on(
            runtime.handle(),
            config.clone(),
            Arc::clone(&client),
            Arc::clone(&output_guard),
            Some(audit),
        )
        .map_err(|err| err.to_string())?;

        let wake_cb = waker.clone();
        queue.set_wake_callback(Some(Arc::new(move || {
            let _ = tx.send(AppEvent::QueueUpdated);
            if let Some(w) = &wake_cb {
                w();
            }
        })));

        Ok(Self {
            runtime,
            config,
            session_store,
            client,
            output_guard,
            queue,
        })
    }

    pub fn shutdown(&mut self) {
        let timeout_secs = self.config.queue.shutdown_timeout_seconds.clamp(0.5, 30.0);
        let timeout = Duration::from_secs_f64(timeout_secs);
        self.queue.set_wake_callback(None);
        let _ = self.runtime.block_on(self.queue.shutdown(timeout));
    }
}

/// Root reactive state for the LyraBooks desktop application.
pub struct AppState {
    pub headless: bool,
    pub translator: Translator,
    pub preferences: DesktopPreferences,
    pub preferences_path: Option<PathBuf>,
    pub output_dir: PathBuf,
    pub theme_mode: ThemeMode,

    // Session state
    pub auth_status: AuthStatus,
    pub auth_loading: bool,
    pub auth_saving: bool,
    pub cookies_count: usize,
    pub cookie_preview: Vec<MaskedCookie>,
    pub cookie_editor_open: bool,
    pub cookies_input: TextEdit,
    pub session_error: Option<(Option<ErrorCode>, String)>,

    // Search state
    pub search_input: TextEdit,
    pub search_scope: SearchScope,
    pub search_loading: bool,
    pub search_results: Vec<BookSummary>,
    pub search_error: Option<(Option<ErrorCode>, String)>,
    pub direct_ref: Option<DirectBookRef>,
    pub search_has_queried: bool,

    // Selected book & chapter selection
    pub selected_book_id: Option<String>,
    pub selected_metadata: Option<BookMetadata>,
    pub book_loading: bool,
    pub book_error: Option<(Option<ErrorCode>, String)>,
    pub chapters: Vec<ChapterInfo>,
    pub selected_chapters: HashSet<usize>,
    pub chapter_filter: TextEdit,
    pub chapter_range_start: TextEdit,
    pub chapter_range_end: TextEdit,
    pub selected_format: DownloadFormat,
    pub skip_images: bool,

    // Queue & downloads
    pub jobs: Vec<DownloadJobRecord>,
    pub download_submitting: bool,
    pub download_error: Option<(Option<ErrorCode>, String)>,

    // Overlays & modals
    pub settings_open: bool,
    pub shortcuts_open: bool,
    pub toasts: Vec<ToastItem>,
    next_toast_id: u64,
    last_clock: f64,

    // Cover thumbnails & async wake plumbing
    pub cover_cache: Option<ImageCache>,
    pub covers: HashMap<String, Image>,
    pub pending_covers: HashSet<String>,
    pub waker: Option<Waker>,
    pub events_tx: mpsc::Sender<AppEvent>,
    pub events_rx: mpsc::Receiver<AppEvent>,
    pub live: Option<LiveServices>,

    // Monotonic request sequence numbers to drop stale responses
    auth_seq: u64,
    search_seq: u64,
    book_seq: u64,
    sim_job_seq: i64,
    pub chapters_version: u64,
}

impl AppState {
    /// Initializes application state.
    ///
    /// CRITICAL SAFETY GUARD:
    /// When `rune::is_headless()` is true, initializes pure in-memory offline/fixture
    /// state and NEVER opens SQLite DBs, key files, `preferences.json`, `./data/*`,
    /// or live network/queue workers.
    pub fn init() -> Self {
        let headless = rune::is_headless();
        let (events_tx, events_rx) = mpsc::channel();

        if headless {
            return Self::new_offline(true, events_tx, events_rx);
        }

        let live = LiveServices::boot(None, events_tx.clone());
        match live {
            Ok(services) => {
                let pref_path = services.config.preferences_path();
                let preferences = DesktopPreferences::load(&pref_path).unwrap_or_default();
                let output_dir = preferences
                    .last_output_dir
                    .clone()
                    .and_then(|dir| services.output_guard.validate_output_dir(&dir).ok())
                    .unwrap_or_else(|| services.config.paths.output_dir.clone());
                let jobs = services.queue.list_recent(25).unwrap_or_default();
                let theme_mode = preferences.theme;
                let selected_format = preferences.default_format;
                let skip_images = preferences.skip_images;
                let translator = Translator::new(Language::from(preferences.language));

                Self {
                    headless: false,
                    translator,
                    preferences,
                    preferences_path: Some(pref_path),
                    output_dir,
                    theme_mode,
                    auth_status: AuthStatus {
                        valid: false,
                        reason: None,
                        expires_at: None,
                    },
                    auth_loading: false,
                    auth_saving: false,
                    cookies_count: 0,
                    cookie_preview: Vec::new(),
                    cookie_editor_open: false,
                    cookies_input: TextEdit::new(""),
                    session_error: None,
                    search_input: TextEdit::new(""),
                    search_scope: SearchScope::All,
                    search_loading: false,
                    search_results: Vec::new(),
                    search_error: None,
                    direct_ref: None,
                    search_has_queried: false,
                    selected_book_id: None,
                    selected_metadata: None,
                    book_loading: false,
                    book_error: None,
                    chapters: Vec::new(),
                    selected_chapters: HashSet::new(),
                    chapter_filter: TextEdit::new(""),
                    chapter_range_start: TextEdit::new(""),
                    chapter_range_end: TextEdit::new(""),
                    selected_format,
                    skip_images,
                    jobs,
                    download_submitting: false,
                    download_error: None,
                    settings_open: false,
                    shortcuts_open: false,
                    toasts: Vec::new(),
                    next_toast_id: 1,
                    last_clock: 0.0,
                    cover_cache: None,
                    covers: HashMap::new(),
                    pending_covers: HashSet::new(),
                    waker: None,
                    events_tx,
                    events_rx,
                    live: Some(services),
                    auth_seq: 0,
                    search_seq: 0,
                    book_seq: 0,
                    sim_job_seq: 1,
                    chapters_version: 1,
                }
            }
            Err(err) => {
                let mut state = Self::new_offline(false, events_tx, events_rx);
                state.session_error = Some((None, err));
                state.cookie_editor_open = true;
                state
            }
        }
    }

    /// Creates a clean in-memory state with zero disk or network access.
    pub fn new_offline(
        headless: bool,
        events_tx: mpsc::Sender<AppEvent>,
        events_rx: mpsc::Receiver<AppEvent>,
    ) -> Self {
        let preferences = DesktopPreferences {
            recent_searches: vec![
                "rust".to_string(),
                "distributed systems".to_string(),
                "kubernetes".to_string(),
            ],
            ..Default::default()
        };
        let translator = Translator::new(Language::from(preferences.language));
        Self {
            headless,
            translator,
            preferences,
            preferences_path: None,
            output_dir: PathBuf::from("/tmp/lyrabooks-output"),
            theme_mode: ThemeMode::System,
            auth_status: AuthStatus {
                valid: false,
                reason: Some("missing_session".to_string()),
                expires_at: None,
            },
            auth_loading: false,
            auth_saving: false,
            cookies_count: 0,
            cookie_preview: Vec::new(),
            cookie_editor_open: true,
            cookies_input: TextEdit::new(""),
            session_error: None,
            search_input: TextEdit::new(""),
            search_scope: SearchScope::All,
            search_loading: false,
            search_results: Vec::new(),
            search_error: None,
            direct_ref: None,
            search_has_queried: false,
            selected_book_id: None,
            selected_metadata: None,
            book_loading: false,
            book_error: None,
            chapters: Vec::new(),
            selected_chapters: HashSet::new(),
            chapter_filter: TextEdit::new(""),
            chapter_range_start: TextEdit::new(""),
            chapter_range_end: TextEdit::new(""),
            selected_format: DownloadFormat::Epub,
            skip_images: false,
            jobs: Vec::new(),
            download_submitting: false,
            download_error: None,
            settings_open: false,
            shortcuts_open: false,
            toasts: Vec::new(),
            next_toast_id: 1,
            last_clock: 0.0,
            cover_cache: None,
            covers: HashMap::new(),
            pending_covers: HashSet::new(),
            waker: None,
            events_tx,
            events_rx,
            live: None,
            auth_seq: 0,
            search_seq: 0,
            book_seq: 0,
            sim_job_seq: 1,
            chapters_version: 1,
        }
    }

    pub fn setup_waker(&mut self, waker: Waker) {
        self.cover_cache = Some(ImageCache::new(waker.clone()));
        self.waker = Some(waker.clone());
        if let Some(live) = &self.live {
            let tx = self.events_tx.clone();
            live.queue.set_wake_callback(Some(Arc::new(move || {
                let _ = tx.send(AppEvent::QueueUpdated);
                waker();
            })));
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(live) = &mut self.live {
            live.shutdown();
        }
    }

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.last_clock = clock;
        let mut changed = false;

        let mut queue_updated = false;
        while let Ok(ev) = self.events_rx.try_recv() {
            if matches!(ev, AppEvent::QueueUpdated) {
                queue_updated = true;
            } else {
                changed |= self.handle_event(ev, tx);
            }
        }
        if queue_updated {
            changed |= self.handle_event(AppEvent::QueueUpdated, tx);
        }

        let before = self.toasts.len();
        self.toasts.retain(|t| t.expires_at > clock);
        if self.toasts.len() != before {
            changed = true;
        }

        changed
    }

    fn handle_event(&mut self, ev: AppEvent, _tx: &mut Tx) -> bool {
        match ev {
            AppEvent::AuthLoaded {
                seq,
                status,
                preview,
                cookies_count,
            } => {
                if seq < self.auth_seq {
                    return false;
                }
                self.auth_loading = false;
                self.cookie_preview = preview;
                self.cookies_count = cookies_count;
                match status {
                    Ok(auth) => {
                        self.auth_status = auth.clone();
                        self.session_error = None;
                        self.cookie_editor_open = !auth.valid;
                    }
                    Err(err) => {
                        self.auth_status.valid = false;
                        self.session_error = Some(err);
                    }
                }
                true
            }
            AppEvent::AuthSaved { seq, result } => {
                if seq < self.auth_seq {
                    return false;
                }
                self.auth_saving = false;
                match result {
                    Ok((status, preview, count)) => {
                        self.auth_status = status.clone();
                        self.cookie_preview = preview;
                        self.cookies_count = count;
                        self.session_error = None;
                        if status.valid {
                            self.cookie_editor_open = false;
                            self.cookies_input.clear();
                            let msg = self
                                .translator
                                .t("download.notifications.cookies_saved")
                                .to_string();
                            self.push_toast(msg, None, ToastTone::Success);
                        } else {
                            let msg = self.translator.t("auth.status.invalid").to_string();
                            self.push_toast(msg, None, ToastTone::Warning);
                        }
                    }
                    Err((code, msg)) => {
                        let translated = self.translate_err(code.as_ref(), &msg);
                        self.session_error = Some((code, msg));
                        let title = self
                            .translator
                            .t("download.notifications.cookies_error")
                            .to_string();
                        self.push_toast(title, Some(translated), ToastTone::Error);
                    }
                }
                true
            }
            AppEvent::SearchCompleted { seq, query, result } => {
                if seq < self.search_seq {
                    return false;
                }
                self.search_loading = false;
                self.search_has_queried = true;
                match result {
                    Ok(books) => {
                        self.search_results = books;
                        self.search_error = None;
                        self.preferences.push_recent_search(&query);
                        self.persist_preferences();
                        self.prefetch_result_covers();
                    }
                    Err(err) => {
                        self.search_error = Some(err);
                    }
                }
                true
            }
            AppEvent::BookLoaded {
                seq,
                book_id,
                metadata,
                chapters,
            } => {
                if seq < self.book_seq || self.selected_book_id.as_deref() != Some(book_id.as_str())
                {
                    return false;
                }
                self.book_loading = false;
                match metadata {
                    Ok(meta) => {
                        if let Some(url) = &meta.cover_url {
                            self.request_cover(url);
                        }
                        self.selected_metadata = Some(meta);
                        self.book_error = None;
                    }
                    Err(err) => {
                        self.book_error = Some(err);
                    }
                }
                match chapters {
                    Ok(list) => {
                        self.selected_chapters = (0..list.len()).collect();
                        self.chapters = list;
                        self.bump_chapters_version();
                    }
                    Err(err) => {
                        if self.book_error.is_none() {
                            self.book_error = Some(err);
                        }
                    }
                }
                self.retain_visible_covers();
                true
            }
            AppEvent::CoverLoaded { url, bytes } => {
                self.pending_covers.remove(&url);
                if let (Some(cache), Some(bytes)) = (&self.cover_cache, bytes)
                    && (self
                        .search_results
                        .iter()
                        .any(|b| b.cover_url.as_ref() == Some(&url))
                        || self
                            .selected_metadata
                            .as_ref()
                            .and_then(|m| m.cover_url.as_ref())
                            == Some(&url))
                {
                    self.covers.insert(url, cache.load_scaled(bytes, 96.0, 2.0));
                    return true;
                }
                false
            }
            AppEvent::QueueUpdated => {
                self.sync_live_jobs();
                true
            }
            AppEvent::QueueError { code, message } => {
                self.download_submitting = false;
                let translated = self.translate_err(code.as_ref(), &message);
                self.download_error = Some((code, message));
                let title = self
                    .translator
                    .t("download.notifications.download_error")
                    .to_string();
                self.push_toast(title, Some(translated), ToastTone::Error);
                true
            }
        }
    }

    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        self.translator.t(key)
    }

    pub fn translate_err(&self, code: Option<&ErrorCode>, fallback: &str) -> String {
        self.translator.translate_error(code, fallback)
    }

    pub fn push_toast(
        &mut self,
        title: impl Into<String>,
        description: Option<String>,
        tone: ToastTone,
    ) {
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        self.toasts.push(ToastItem {
            id,
            title: title.into(),
            description,
            tone,
            expires_at: self.last_clock + TOAST_TTL_SECS,
        });
        while self.toasts.len() > MAX_TOASTS {
            self.toasts.remove(0);
        }
    }

    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    pub fn persist_preferences(&mut self) -> bool {
        if !self.headless
            && let Some(path) = &self.preferences_path
            && let Err(error) = self.preferences.save(path)
        {
            self.push_toast(
                self.t("settings.save_failed").to_owned(),
                Some(error.to_string()),
                ToastTone::Error,
            );
            return false;
        }
        true
    }

    pub fn set_language(&mut self, lang: Language) {
        self.translator = Translator::new(lang);
        self.preferences.language = match lang {
            Language::Es => UiLanguage::Es,
            Language::En => UiLanguage::En,
        };
        self.persist_preferences();
    }

    pub fn toggle_language(&mut self) {
        let next = self.translator.language().toggle();
        self.set_language(next);
    }

    pub fn set_theme(&mut self, mode: ThemeMode, tx: &mut Tx) {
        self.theme_mode = mode;
        self.preferences.theme = mode;
        self.persist_preferences();
        tx.set_color_scheme(theme_mode_to_color_scheme(mode));
        tx.color_motion(tok::motion::CALM);
    }

    pub fn cycle_theme(&mut self, tx: &mut Tx) {
        let next = match self.theme_mode {
            ThemeMode::System => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::System,
        };
        self.set_theme(next, tx);
    }

    pub fn toggle_session_editor(&mut self) {
        self.cookie_editor_open = !self.cookie_editor_open;
    }

    pub fn set_session_editor(&mut self, open: bool) {
        self.cookie_editor_open = open;
    }

    pub fn spawn_initial_auth_check(&mut self) {
        let Some(live) = &self.live else { return };
        self.auth_seq = self.auth_seq.saturating_add(1);
        let seq = self.auth_seq;
        self.auth_loading = true;
        let client = Arc::clone(&live.client);
        let store = Arc::clone(&live.session_store);
        let tx = self.events_tx.clone();
        let waker = self.waker.clone();

        live.runtime.spawn(async move {
            let records = store.load_cookie_records(false).unwrap_or_default();
            let preview = preview_cookies(&records);
            let cookies_count = records.len();
            let status = client.auth.get_status().await.map_err(err_pair);
            let _ = tx.send(AppEvent::AuthLoaded {
                seq,
                status,
                preview,
                cookies_count,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn refresh_session(&mut self) {
        if !self.headless && self.live.is_none() {
            return;
        }
        if let Some(live) = &self.live {
            self.auth_seq = self.auth_seq.saturating_add(1);
            let seq = self.auth_seq;
            self.auth_loading = true;
            let client = Arc::clone(&live.client);
            let store = Arc::clone(&live.session_store);
            let tx = self.events_tx.clone();
            let waker = self.waker.clone();
            live.runtime.spawn(async move {
                let records = store.load_cookie_records(false).unwrap_or_default();
                let preview = preview_cookies(&records);
                let cookies_count = records.len();
                let status = client.auth.get_status().await.map_err(err_pair);
                let _ = tx.send(AppEvent::AuthLoaded {
                    seq,
                    status,
                    preview,
                    cookies_count,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            return;
        }

        // Offline / headless deterministic verification
        if self.cookie_preview.is_empty() {
            self.auth_status = AuthStatus {
                valid: false,
                reason: Some("not_authenticated".to_string()),
                expires_at: None,
            };
            let msg = self.translator.t("auth.status.invalid").to_string();
            self.push_toast(msg, None, ToastTone::Info);
        } else {
            self.auth_status = AuthStatus {
                valid: true,
                reason: None,
                expires_at: Some("2027-01-15T12:00:00Z".to_string()),
            };
            let msg = self.translator.t("auth.status.valid").to_string();
            self.push_toast(msg, None, ToastTone::Info);
        }
    }

    pub fn paste_cookies(&mut self, tx: &mut Tx) {
        tx.read_clipboard(|s: &mut AppState, content, _| {
            let text = content.text();
            if !text.trim().is_empty() {
                s.cookies_input.replace_text(text.to_string());
                s.session_error = None;
                let msg = s.translator.t("auth.cookies.paste").to_string();
                s.push_toast(msg, None, ToastTone::Info);
            }
        });
    }

    pub fn format_cookies_json(&mut self) {
        let raw = self.cookies_input.text.trim().to_string();
        if raw.is_empty() {
            return;
        }
        match normalize_cookie_records_payload(&raw) {
            Ok(records) => {
                if let Ok(pretty) = serde_json::to_string_pretty(&records) {
                    self.cookies_input.replace_text(pretty);
                }
                self.session_error = None;
                let msg = self.translator.t("auth.cookies.format_json").to_string();
                self.push_toast(msg, None, ToastTone::Info);
            }
            Err(err) => {
                let pair = err_pair(err);
                let translated = self.translate_err(pair.0.as_ref(), &pair.1);
                self.session_error = Some(pair);
                let title = self
                    .translator
                    .t("download.notifications.cookies_error")
                    .to_string();
                self.push_toast(title, Some(translated), ToastTone::Warning);
            }
        }
    }

    pub fn save_cookies(&mut self) {
        if !self.headless && self.live.is_none() {
            return;
        }
        let raw = self.cookies_input.text.trim().to_string();
        if raw.is_empty() {
            let msg = self
                .translator
                .t("errors.codes.invalid_cookies_payload")
                .to_string();
            self.session_error = Some((Some(ErrorCode::InvalidCookiesPayload), msg.clone()));
            let title = self.translator.t("errors.cookies_required").to_string();
            self.push_toast(title, Some(msg), ToastTone::Warning);
            return;
        }

        if let Some(live) = &self.live {
            self.auth_seq = self.auth_seq.saturating_add(1);
            let seq = self.auth_seq;
            self.auth_saving = true;
            self.session_error = None;
            let client = Arc::clone(&live.client);
            let store = Arc::clone(&live.session_store);
            let tx = self.events_tx.clone();
            let waker = self.waker.clone();

            live.runtime.spawn(async move {
                let res = match normalize_cookie_records_payload(&raw) {
                    Ok(records) => {
                        let preview = preview_cookies(&records);
                        let count = records.len();
                        match client.auth.save_and_verify_cookies(&raw).await {
                            Ok(status) => {
                                let final_preview = if let Ok(stored) = store.get_cookie_records() {
                                    preview_cookies(&stored)
                                } else {
                                    preview
                                };
                                Ok((status, final_preview, count))
                            }
                            Err(err) => Err(err_pair(err)),
                        }
                    }
                    Err(err) => Err(err_pair(err)),
                };
                let _ = tx.send(AppEvent::AuthSaved { seq, result: res });
                if let Some(w) = waker {
                    w();
                }
            });
            return;
        }

        // Offline / headless validation using core's real normalizer
        match normalize_cookie_records_payload(&raw) {
            Ok(records) => {
                self.cookie_preview = preview_cookies(&records);
                self.cookies_count = records.len();
                self.auth_status = AuthStatus {
                    valid: true,
                    reason: None,
                    expires_at: Some("2027-01-15T12:00:00Z".to_string()),
                };
                self.session_error = None;
                self.cookie_editor_open = false;
                self.cookies_input.clear();
                let msg = self
                    .translator
                    .t("download.notifications.cookies_saved")
                    .to_string();
                self.push_toast(msg, None, ToastTone::Success);
            }
            Err(err) => {
                let pair = err_pair(err);
                let translated = self.translate_err(pair.0.as_ref(), &pair.1);
                self.session_error = Some(pair);
                let title = self
                    .translator
                    .t("download.notifications.cookies_error")
                    .to_string();
                self.push_toast(title, Some(translated), ToastTone::Error);
            }
        }
    }

    pub fn update_direct_book_detection(&mut self) {
        let q = self.search_input.text.trim();
        self.direct_ref = parse_oreilly_url_or_isbn(q);
    }

    pub fn clear_search(&mut self) {
        self.search_seq = self.search_seq.saturating_add(1);
        self.search_loading = false;
        self.search_input.clear();
        self.direct_ref = None;
        self.search_results.clear();
        self.retain_visible_covers();
        self.search_error = None;
        self.search_has_queried = false;
    }

    pub fn set_search_scope(&mut self, scope: SearchScope) {
        if self.search_scope != scope {
            self.search_scope = scope;
            if !self.search_input.text.trim().is_empty() {
                self.submit_search();
            }
        }
    }

    pub fn pick_topic(&mut self, topic: &str) {
        self.search_input.replace_text(topic.to_string());
        self.update_direct_book_detection();
        self.submit_search();
    }

    pub fn select_direct_book(&mut self) {
        if let Some(direct) = self.direct_ref.clone() {
            let summary = direct.into_summary();
            let id = summary.id.clone();
            self.select_book(&id, Some(summary));
        }
    }

    pub fn submit_search(&mut self) {
        if !self.headless && self.live.is_none() {
            return;
        }
        self.update_direct_book_detection();
        let query = self.search_input.text.trim().to_string();
        if query.is_empty() {
            self.clear_search();
            return;
        }

        if let Some(live) = &self.live {
            self.search_seq = self.search_seq.saturating_add(1);
            let seq = self.search_seq;
            self.search_loading = true;
            self.search_error = None;
            let client = Arc::clone(&live.client);
            let scope = self.search_scope;
            let q = query.clone();
            let tx = self.events_tx.clone();
            let waker = self.waker.clone();

            live.runtime.spawn(async move {
                let result = client.books.search(&q, 24, scope).await.map_err(err_pair);
                let _ = tx.send(AppEvent::SearchCompleted {
                    seq,
                    query: q,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            return;
        }

        // Offline / headless deterministic search over fixture catalog
        let q_lower = query.to_lowercase();
        let catalog = fixture_books();
        let mut matched: Vec<BookSummary> = catalog
            .iter()
            .filter(|b| match self.search_scope {
                SearchScope::All => {
                    b.title.to_lowercase().contains(&q_lower)
                        || b.authors
                            .iter()
                            .any(|a| a.to_lowercase().contains(&q_lower))
                        || b.publishers
                            .iter()
                            .any(|p| p.to_lowercase().contains(&q_lower))
                        || b.id.contains(&q_lower)
                }
                SearchScope::Title => b.title.to_lowercase().contains(&q_lower),
                SearchScope::Author => b
                    .authors
                    .iter()
                    .any(|a| a.to_lowercase().contains(&q_lower)),
                SearchScope::Publisher => b
                    .publishers
                    .iter()
                    .any(|p| p.to_lowercase().contains(&q_lower)),
            })
            .cloned()
            .collect();
        if matched.is_empty() {
            matched = catalog;
        }
        self.search_results = matched;
        self.search_error = None;
        self.search_has_queried = true;
        self.preferences.push_recent_search(&query);
    }

    pub fn clear_recent_searches(&mut self) {
        self.preferences.recent_searches.clear();
        self.persist_preferences();
    }

    pub fn remove_recent_search(&mut self, query: &str) {
        self.preferences
            .recent_searches
            .retain(|item| item != query);
        self.persist_preferences();
    }

    pub fn bump_chapters_version(&mut self) {
        self.chapters_version = self.chapters_version.saturating_add(1);
    }

    pub fn select_matching_chapters(&mut self) {
        if !self.selected_format.supports_chapter_selection() {
            return;
        }
        let matching = self.filtered_chapter_indices();
        for idx in matching {
            self.selected_chapters.insert(idx);
        }
        self.bump_chapters_version();
    }

    pub fn reveal_path(&mut self, path: &str, tx: &mut Tx) {
        if tx.reveal_path(Path::new(path)).is_ok() {
            let msg = self
                .translator
                .t("download.progress.location_opened")
                .to_string();
            self.push_toast(msg, None, ToastTone::Info);
        }
    }

    pub fn open_output_folder(&mut self, tx: &mut Tx) {
        if tx.open_path(&self.output_dir).is_ok() {
            let msg = self
                .translator
                .t("download.progress.location_opened")
                .to_string();
            self.push_toast(msg, None, ToastTone::Info);
        }
    }

    pub fn copy_path(&mut self, path: &str, tx: &mut Tx) {
        tx.copy(path);
        let msg = self
            .translator
            .t("download.progress.path_copied")
            .to_string();
        self.push_toast(msg, None, ToastTone::Info);
    }

    pub fn select_book(&mut self, book_id: &str, summary_hint: Option<BookSummary>) {
        if !self.headless && self.live.is_none() {
            return;
        }
        self.selected_metadata = None;
        self.chapters.clear();
        self.selected_chapters.clear();
        self.bump_chapters_version();
        self.download_error = None;
        self.selected_book_id = Some(book_id.to_string());
        self.book_error = None;
        self.chapter_filter.clear();
        self.chapter_range_start.clear();
        self.chapter_range_end.clear();

        if let Some(live) = &self.live {
            self.book_seq = self.book_seq.saturating_add(1);
            let seq = self.book_seq;
            self.book_loading = true;
            if let Some(summary) = summary_hint {
                self.selected_metadata = Some(metadata_from_summary(&summary));
            }
            let client = Arc::clone(&live.client);
            let id = book_id.to_string();
            let tx = self.events_tx.clone();
            let waker = self.waker.clone();

            live.runtime.spawn(async move {
                let meta_res = client.books.get_metadata(&id).await;
                let chapters_res = match &meta_res {
                    Ok(meta) => client.chapters.fetch_chapters(&id, Some(meta)).await,
                    Err(_) => client.chapters.fetch_chapters(&id, None).await,
                };
                let _ = tx.send(AppEvent::BookLoaded {
                    seq,
                    book_id: id,
                    metadata: meta_res.map_err(err_pair),
                    chapters: chapters_res.map_err(err_pair),
                });
                if let Some(w) = waker {
                    w();
                }
            });
            return;
        }

        // Offline / headless fixture lookup
        let summary = summary_hint
            .or_else(|| {
                self.search_results
                    .iter()
                    .find(|b| b.id == book_id)
                    .cloned()
            })
            .or_else(|| fixture_books().into_iter().find(|b| b.id == book_id))
            .unwrap_or_else(|| {
                let mut first = fixture_books().remove(0);
                first.id = book_id.to_string();
                first
            });
        let meta = metadata_from_summary(&summary);
        let chapters = fixture_chapters(&summary.id);
        self.selected_chapters = (0..chapters.len()).collect();
        self.selected_metadata = Some(meta);
        self.chapters = chapters;
        self.book_loading = false;
        self.bump_chapters_version();
    }

    pub fn set_format(&mut self, fmt: DownloadFormat) {
        self.selected_format = fmt;
        self.download_error = None;
        self.bump_chapters_version();
    }

    pub fn toggle_skip_images(&mut self, next: bool) {
        self.skip_images = next;
    }

    pub fn toggle_chapter(&mut self, idx: usize) {
        if !self.selected_format.supports_chapter_selection() {
            return;
        }
        if self.selected_chapters.contains(&idx) {
            self.selected_chapters.remove(&idx);
        } else if idx < self.chapters.len() {
            self.selected_chapters.insert(idx);
        }
        self.bump_chapters_version();
    }

    pub fn select_all_chapters(&mut self) {
        if !self.selected_format.supports_chapter_selection() {
            return;
        }
        self.selected_chapters = (0..self.chapters.len()).collect();
        self.bump_chapters_version();
    }

    pub fn clear_chapters(&mut self) {
        if !self.selected_format.supports_chapter_selection() {
            return;
        }
        self.selected_chapters.clear();
        self.bump_chapters_version();
    }

    pub fn invert_chapters(&mut self) {
        if !self.selected_format.supports_chapter_selection() {
            return;
        }
        let mut next = HashSet::new();
        for idx in 0..self.chapters.len() {
            if !self.selected_chapters.contains(&idx) {
                next.insert(idx);
            }
        }
        self.selected_chapters = next;
        self.bump_chapters_version();
    }

    pub fn apply_chapter_range(&mut self) {
        if !self.selected_format.supports_chapter_selection() || self.chapters.is_empty() {
            return;
        }
        let total = self.chapters.len();
        let start_1 = self
            .chapter_range_start
            .text
            .trim()
            .parse::<usize>()
            .unwrap_or(1)
            .clamp(1, total);
        let end_1 = self
            .chapter_range_end
            .text
            .trim()
            .parse::<usize>()
            .unwrap_or(total)
            .clamp(start_1, total);
        self.selected_chapters = ((start_1 - 1)..end_1).collect();
        self.bump_chapters_version();
    }

    pub fn apply_chapter_preset(&mut self, preset: ChapterPreset) {
        if !self.selected_format.supports_chapter_selection() || self.chapters.is_empty() {
            return;
        }
        let total = self.chapters.len();
        match preset {
            ChapterPreset::FirstFive => {
                self.selected_chapters = (0..total.min(5)).collect();
            }
            ChapterPreset::FirstTen => {
                self.selected_chapters = (0..total.min(10)).collect();
            }
            ChapterPreset::LastFive => {
                let start = total.saturating_sub(5);
                self.selected_chapters = (start..total).collect();
            }
            ChapterPreset::FirstHalf => {
                let half = (total / 2).max(1);
                self.selected_chapters = (0..half).collect();
            }
            ChapterPreset::CoreChapters => {
                let filtered: HashSet<usize> = self
                    .chapters
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, ch)| {
                        let lower = ch.title.to_lowercase();
                        let skip = lower.contains("cover")
                            || lower.contains("copyright")
                            || lower.contains("dedication")
                            || lower.contains("index")
                            || lower.contains("colophon")
                            || lower.contains("table of contents");
                        (!skip).then_some(idx)
                    })
                    .collect();
                if filtered.is_empty() {
                    self.selected_chapters = (0..total).collect();
                } else {
                    self.selected_chapters = filtered;
                }
            }
        }
        self.bump_chapters_version();
    }

    pub fn filtered_chapter_indices(&self) -> Vec<usize> {
        let filter = self.chapter_filter.text.trim().to_lowercase();
        self.chapters
            .iter()
            .enumerate()
            .filter_map(|(idx, ch)| {
                if filter.is_empty()
                    || ch.title.to_lowercase().contains(&filter)
                    || (idx + 1).to_string().contains(&filter)
                {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn active_job(&self) -> Option<&DownloadJobRecord> {
        self.jobs
            .iter()
            .find(|j| j.status.is_active())
            .or_else(|| self.jobs.iter().find(|j| j.status == JobStatus::Queued))
            .or_else(|| self.jobs.first())
    }

    pub fn has_active_download(&self) -> bool {
        self.active_job().is_some_and(|job| {
            !job.status.is_terminal()
                && job.status != JobStatus::Finalizing
                && !job.cancel_requested
        })
    }

    pub fn can_start_download(&self) -> bool {
        self.selected_book_id.is_some()
            && !self.book_loading
            && !self.download_submitting
            && (self.headless || self.live.is_some())
            && (!self.selected_format.supports_chapter_selection()
                || !self.selected_chapters.is_empty())
    }

    pub fn start_download(&mut self) {
        let Some(book_id) = self.selected_book_id.clone() else {
            let msg = self
                .translator
                .t("errors.codes.book_id_required")
                .to_string();
            self.download_error = Some((Some(ErrorCode::BookIdRequired), msg.clone()));
            self.push_toast(msg, None, ToastTone::Warning);
            return;
        };
        if !self.can_start_download() {
            return;
        }
        let selected_chapters = self.selected_format.supports_chapter_selection().then(|| {
            let mut list: Vec<usize> = self.selected_chapters.iter().copied().collect();
            list.sort_unstable();
            list
        });

        let formats = vec![self.selected_format];
        let skip_images = self.skip_images;
        let output_dir = self.output_dir.clone();
        self.download_error = None;

        if let Some(live) = &self.live {
            match live.queue.enqueue_download(
                &book_id,
                formats,
                selected_chapters,
                &output_dir,
                skip_images,
            ) {
                Ok(record) => {
                    self.sync_live_jobs();
                    let title = self
                        .translator
                        .t("download.notifications.download_started")
                        .to_string();
                    self.push_toast(title, Some(record.book_id), ToastTone::Success);
                }
                Err(err) => {
                    let pair = err_pair(err);
                    let translated = self.translate_err(pair.0.as_ref(), &pair.1);
                    self.download_error = Some(pair);
                    let title = self
                        .translator
                        .t("download.notifications.download_error")
                        .to_string();
                    self.push_toast(title, Some(translated), ToastTone::Error);
                }
            }
            return;
        }

        // Offline / headless simulated queue entry
        let seq = self.sim_job_seq;
        self.sim_job_seq += 1;
        let title = self
            .selected_metadata
            .as_ref()
            .map(|m| m.title.clone())
            .unwrap_or_else(|| book_id.clone());
        let total = selected_chapters
            .as_ref()
            .map(|v| v.len())
            .unwrap_or_else(|| self.chapters.len().max(1));
        let first_chapter = self
            .chapters
            .first()
            .map(|c| c.title.clone())
            .unwrap_or_else(|| "Chapter 1".to_string());

        let record = DownloadJobRecord {
            seq,
            job_id: format!("job-headless-{seq}"),
            book_id,
            formats,
            selected_chapters,
            output_dir,
            skip_images,
            status: JobStatus::ProcessingChapters,
            percentage: 12,
            message: String::new(),
            eta_seconds: Some(42),
            current_chapter: 1,
            total_chapters: total,
            chapter_title: first_chapter,
            title: Some(title.clone()),
            epub: None,
            pdf: Vec::new(),
            error: None,
            code: None,
            details: None,
            trace_log: None,
            cancel_requested: false,
            queue_position: Some(1),
            created_at: 1_736_502_600.0,
            updated_at: 1_736_502_605.0,
            started_at: Some(1_736_502_601.0),
            finished_at: None,
        };
        self.jobs.insert(0, record);
        let msg = self
            .translator
            .t("download.notifications.download_started")
            .to_string();
        self.push_toast(msg, Some(title), ToastTone::Success);
    }

    pub fn cancel_active_download(&mut self) {
        if self.has_active_download()
            && let Some(job) = self.active_job()
        {
            self.cancel_job_by_id(&job.job_id.clone());
        }
    }

    pub fn cancel_job_by_id(&mut self, job_id: &str) {
        if !self.headless && self.live.is_none() {
            return;
        }
        if let Some(live) = &self.live {
            match live.queue.cancel_job(job_id) {
                Ok(res) => {
                    self.sync_live_jobs();
                    let msg = match res.outcome {
                        CancelOutcome::CancelledImmediately | CancelOutcome::CancelSignalled => {
                            self.translator
                                .t("download.notifications.download_cancelled")
                                .to_string()
                        }
                        CancelOutcome::TooLate => {
                            self.translator.t("queue.status.finalizing").to_string()
                        }
                        CancelOutcome::AlreadyTerminal | CancelOutcome::NotFound => {
                            self.translator.t("download.progress.completed").to_string()
                        }
                    };
                    self.push_toast(msg, None, ToastTone::Info);
                }
                Err(err) => {
                    let pair = err_pair(err);
                    let translated = self.translate_err(pair.0.as_ref(), &pair.1);
                    self.push_toast(
                        self.translator
                            .t("download.notifications.download_error")
                            .to_string(),
                        Some(translated),
                        ToastTone::Error,
                    );
                }
            }
            return;
        }

        if let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id)
            && !job.status.is_terminal()
        {
            job.status = JobStatus::Cancelled;
            job.cancel_requested = true;
            job.eta_seconds = None;
            job.code = Some(ErrorCode::DownloadCancelled);
            job.finished_at = Some(1_736_502_612.0);
            let msg = self
                .translator
                .t("download.notifications.download_cancelled")
                .to_string();
            self.push_toast(msg, None, ToastTone::Info);
        }
    }

    pub fn sync_live_jobs(&mut self) {
        if let Some(live) = &self.live
            && let Ok(list) = live.queue.list_recent(25)
        {
            self.jobs = list;
        }
    }

    pub fn set_output_dir(&mut self, dir: &Path) {
        if !self.headless && self.live.is_none() {
            return;
        }
        if let Some(live) = &self.live {
            match self
                .preferences
                .set_validated_output_dir(dir, &live.output_guard)
            {
                Ok(canonical) => {
                    self.output_dir = canonical;
                    if self.persist_preferences() {
                        let msg = self.translator.t("settings.saved").to_string();
                        self.push_toast(msg, None, ToastTone::Success);
                    }
                }
                Err(err) => {
                    let pair = err_pair(err);
                    let translated = self.translate_err(pair.0.as_ref(), &pair.1);
                    self.push_toast(
                        self.translator
                            .t("errors.codes.invalid_output_dir")
                            .to_string(),
                        Some(translated),
                        ToastTone::Error,
                    );
                }
            }
            return;
        }
        self.output_dir = dir.to_path_buf();
        self.preferences.last_output_dir = Some(dir.to_path_buf());
        let msg = self.translator.t("settings.saved").to_string();
        self.push_toast(msg, None, ToastTone::Success);
    }

    pub fn browse_output_dir(&mut self, tx: &mut Tx) {
        let opts = rune::FileDialogOptions {
            title: self.translator.t("settings.output_dir").to_string(),
            directory: Some(self.output_dir.clone()),
            ..Default::default()
        };
        tx.open_folder(opts, |s: &mut AppState, res, _| {
            if let Ok(Some(path)) = res {
                s.set_output_dir(&path);
            }
        });
    }

    pub fn set_default_format(&mut self, fmt: DownloadFormat) {
        self.preferences.default_format = fmt;
        self.selected_format = fmt;
        self.persist_preferences();
    }

    pub fn toggle_default_skip_images(&mut self, next: bool) {
        self.preferences.skip_images = next;
        self.skip_images = next;
        self.persist_preferences();
    }

    pub fn open_settings(&mut self) {
        self.settings_open = true;
    }

    pub fn close_settings(&mut self) {
        self.settings_open = false;
    }

    pub fn open_shortcuts(&mut self) {
        self.shortcuts_open = true;
    }

    pub fn close_shortcuts(&mut self) {
        self.shortcuts_open = false;
    }

    fn retain_visible_covers(&mut self) {
        let selected = self
            .selected_metadata
            .as_ref()
            .and_then(|m| m.cover_url.as_ref());
        self.covers.retain(|url, _| {
            selected == Some(url)
                || self
                    .search_results
                    .iter()
                    .any(|b| b.cover_url.as_ref() == Some(url))
        });
    }

    fn prefetch_result_covers(&mut self) {
        self.retain_visible_covers();
        let urls: Vec<String> = self
            .search_results
            .iter()
            .take(8)
            .filter_map(|b| b.cover_url.clone())
            .collect();
        for url in urls {
            self.request_cover(&url);
        }
    }

    fn request_cover(&mut self, url: &str) {
        if self.headless || self.covers.contains_key(url) || self.pending_covers.contains(url) {
            return;
        }
        let Some(live) = &self.live else { return };
        self.pending_covers.insert(url.to_string());
        let client = Arc::clone(&live.client);
        let url_owned = url.to_string();
        let tx = self.events_tx.clone();
        let waker = self.waker.clone();

        live.runtime.spawn(async move {
            let bytes = client
                .http
                .get_bytes(&url_owned, false)
                .await
                .ok()
                .map(|b| Arc::from(b.as_ref()));
            let _ = tx.send(AppEvent::CoverLoaded {
                url: url_owned,
                bytes,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }
}

/// Masks a cookie value so plaintext credentials never appear in UI or logs.
#[must_use]
pub fn mask_cookie_value(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= 8 {
        "****".to_string()
    } else {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}...{tail}")
    }
}

/// Builds masked previews for cookie records (never exposing full values).
#[must_use]
pub fn preview_cookies(records: &[CookieRecord]) -> Vec<MaskedCookie> {
    records
        .iter()
        .take(6)
        .map(|c| MaskedCookie {
            name: c.name.clone(),
            masked_value: mask_cookie_value(&c.value),
        })
        .collect()
}

pub fn theme_mode_to_color_scheme(mode: ThemeMode) -> ColorScheme {
    match mode {
        ThemeMode::System => ColorScheme::System,
        ThemeMode::Light => ColorScheme::Light,
        ThemeMode::Dark => ColorScheme::Dark,
    }
}

fn err_pair(err: LyraBooksError) -> (Option<ErrorCode>, String) {
    (Some(err.code), err.message)
}

fn metadata_from_summary(summary: &BookSummary) -> BookMetadata {
    BookMetadata {
        id: summary.id.clone(),
        ourn: format!("urn:orm:book:{}", summary.id),
        title: summary.title.clone(),
        authors: summary.authors.clone(),
        publishers: summary.publishers.clone(),
        description: summary.description.clone(),
        cover_url: summary.cover_url.clone(),
        isbn: summary.isbn.clone(),
        language: "en".to_string(),
        publication_date: summary.publication_date.clone(),
        virtual_pages: summary.virtual_pages,
        chapters_url: None,
        table_of_contents_url: None,
        spine: Vec::new(),
        files: Vec::new(),
    }
}

/// Deterministic fixture catalog used only when `live` backend is absent (headless scenes/tests).
#[must_use]
pub fn fixture_books() -> Vec<BookSummary> {
    vec![
        BookSummary {
            id: "9781098141073".to_string(),
            title: "Programming Rust, 3rd Edition".to_string(),
            authors: vec!["Jim Blandy".to_string(), "Jason Orendorff".to_string()],
            publishers: vec!["O'Reilly Media".to_string()],
            cover_url: None,
            isbn: Some("9781098141073".to_string()),
            publication_date: Some("2025-04".to_string()),
            virtual_pages: Some(736),
            description: Some(
                "Systems programming in Rust covering ownership, lifetimes, async concurrency, and zero-cost abstractions."
                    .to_string(),
            ),
        },
        BookSummary {
            id: "9781098166359".to_string(),
            title: "Designing Data-Intensive Applications, 2nd Edition".to_string(),
            authors: vec!["Martin Kleppmann".to_string()],
            publishers: vec!["O'Reilly Media".to_string()],
            cover_url: None,
            isbn: Some("9781098166359".to_string()),
            publication_date: Some("2026-01".to_string()),
            virtual_pages: Some(648),
            description: Some(
                "Reliable, scalable, and maintainable distributed data systems architecture."
                    .to_string(),
            ),
        },
        BookSummary {
            id: "9781098153427".to_string(),
            title: "Kubernetes Patterns, 2nd Edition".to_string(),
            authors: vec!["Bilgin Ibryam".to_string(), "Roland Huss".to_string()],
            publishers: vec!["O'Reilly Media".to_string()],
            cover_url: None,
            isbn: Some("9781098153427".to_string()),
            publication_date: Some("2024-08".to_string()),
            virtual_pages: Some(360),
            description: Some(
                "Reusable elements for designing cloud-native workloads on Kubernetes.".to_string(),
            ),
        },
        BookSummary {
            id: "9781098137441".to_string(),
            title: "Rust Atomics and Locks".to_string(),
            authors: vec!["Mara Bos".to_string()],
            publishers: vec!["O'Reilly Media".to_string()],
            cover_url: None,
            isbn: Some("9781098137441".to_string()),
            publication_date: Some("2023-02".to_string()),
            virtual_pages: Some(254),
            description: Some(
                "Low-level concurrency, memory ordering, and building synchronization primitives in Rust."
                    .to_string(),
            ),
        },
    ]
}

/// Deterministic fixture chapters for offline/headless scenes & tests.
#[must_use]
pub fn fixture_chapters(book_id: &str) -> Vec<ChapterInfo> {
    let titles = [
        "Cover",
        "Copyright",
        "Preface",
        "Chapter 1. Foundations & Safety Model",
        "Chapter 2. Ownership, Borrowing & Lifetimes",
        "Chapter 3. Error Handling & Traits",
        "Chapter 4. Collections, Iterators & Closures",
        "Chapter 5. Concurrency & Atomics",
        "Chapter 6. Asynchronous Runtime Architecture",
        "Chapter 7. Diagnostics, Benchmarking & Packaging",
        "Index",
    ];
    titles
        .iter()
        .enumerate()
        .map(|(i, title)| ChapterInfo {
            ourn: format!("urn:orm:chapter:{book_id}:{i}"),
            title: (*title).to_string(),
            filename: format!("ch{:02}.xhtml", i + 1),
            content_url: String::new(),
            images: Vec::new(),
            stylesheets: Vec::new(),
            virtual_pages: Some(18 + ((i as u32) * 3) % 27),
            minutes_required: Some(12.0 + f64::from(((i as u32) * 4) % 20)),
        })
        .collect()
}

/// Deterministic fixture queue jobs for `queue-active` scene.
#[must_use]
pub fn fixture_jobs() -> Vec<DownloadJobRecord> {
    vec![
        DownloadJobRecord {
            seq: 3,
            job_id: "job-fixture-active".to_string(),
            book_id: "9781098141073".to_string(),
            formats: vec![DownloadFormat::PdfChapters],
            selected_chapters: Some(vec![3, 4, 5, 6, 7, 8, 9, 10]),
            output_dir: PathBuf::from("/tmp/lyrabooks-output"),
            skip_images: false,
            status: JobStatus::ProcessingChapters,
            percentage: 64,
            message: String::new(),
            eta_seconds: Some(28),
            current_chapter: 5,
            total_chapters: 8,
            chapter_title: "Chapter 5. Concurrency & Atomics".to_string(),
            title: Some("Programming Rust, 3rd Edition".to_string()),
            epub: None,
            pdf: Vec::new(),
            error: None,
            code: None,
            details: None,
            trace_log: None,
            cancel_requested: false,
            queue_position: Some(1),
            created_at: 1_736_502_000.0,
            updated_at: 1_736_502_130.0,
            started_at: Some(1_736_502_002.0),
            finished_at: None,
        },
        DownloadJobRecord {
            seq: 2,
            job_id: "job-fixture-queued".to_string(),
            book_id: "9781098153427".to_string(),
            formats: vec![DownloadFormat::Pdf],
            selected_chapters: Some(vec![0, 1, 2, 3, 4]),
            output_dir: PathBuf::from("/tmp/lyrabooks-output"),
            skip_images: false,
            status: JobStatus::Queued,
            percentage: 0,
            message: String::new(),
            eta_seconds: None,
            current_chapter: 0,
            total_chapters: 5,
            chapter_title: String::new(),
            title: Some("Kubernetes Patterns, 2nd Edition".to_string()),
            epub: None,
            pdf: Vec::new(),
            error: None,
            code: None,
            details: None,
            trace_log: None,
            cancel_requested: false,
            queue_position: Some(2),
            created_at: 1_736_502_100.0,
            updated_at: 1_736_502_100.0,
            started_at: None,
            finished_at: None,
        },
        DownloadJobRecord {
            seq: 1,
            job_id: "job-fixture-done".to_string(),
            book_id: "9781098166359".to_string(),
            formats: vec![DownloadFormat::Epub],
            selected_chapters: None,
            output_dir: PathBuf::from("/tmp/lyrabooks-output"),
            skip_images: false,
            status: JobStatus::Completed,
            percentage: 100,
            message: String::new(),
            eta_seconds: None,
            current_chapter: 11,
            total_chapters: 11,
            chapter_title: String::new(),
            title: Some("Designing Data-Intensive Applications, 2nd Edition".to_string()),
            epub: Some(
                "/tmp/lyrabooks-output/designing-data-intensive-applications.epub".to_string(),
            ),
            pdf: vec![
                "/tmp/lyrabooks-output/designing-data-intensive-applications.pdf".to_string(),
            ],
            error: None,
            code: None,
            details: None,
            trace_log: None,
            cancel_requested: false,
            queue_position: None,
            created_at: 1_736_500_200.0,
            updated_at: 1_736_500_425.0,
            started_at: Some(1_736_500_201.0),
            finished_at: Some(1_736_500_425.0),
        },
    ]
}
