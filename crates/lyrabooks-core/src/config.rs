//! Typed configuration, `.env` loading, key provisioning, and desktop preferences.

use crate::error::{ErrorCode, LyraBooksError, LyraBooksResult};
use crate::models::DownloadFormat;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const API_V2: &str = "/api/v2";
pub const MAX_RECENT_SEARCHES: usize = 5;

/// Runtime environment mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    #[default]
    Development,
    Production,
    Test,
}

impl Environment {
    #[must_use]
    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "development" | "dev" => Some(Self::Development),
            "production" | "prod" => Some(Self::Production),
            "test" | "testing" => Some(Self::Test),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_production(self) -> bool {
        matches!(self, Self::Production)
    }
}

/// Supported UI languages (default is Spanish `"es"` matching legacy LyraBooks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiLanguage {
    #[default]
    Es,
    En,
}

impl UiLanguage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Es => "es",
            Self::En => "en",
        }
    }
}

/// UI theme preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSettings {
    pub host: String,
    pub port: u16,
    pub base_url: String,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 8000,
            base_url: "https://learning.oreilly.com".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSettings {
    pub output_dir: PathBuf,
    pub output_root: PathBuf,
    pub data_dir: PathBuf,
    pub cookies_file: PathBuf,
    pub session_db_file: PathBuf,
    pub download_queue_db: PathBuf,
    pub download_error_log_dir: PathBuf,
}

impl PathSettings {
    fn from_raw(
        base_dir: &Path,
        output_dir_raw: Option<PathBuf>,
        output_root_raw: Option<PathBuf>,
        data_dir_raw: Option<PathBuf>,
        cookies_file_raw: Option<PathBuf>,
        session_db_file_raw: Option<PathBuf>,
        queue: &QueueSettings,
    ) -> Self {
        let output_dir = resolve_rel(
            base_dir,
            output_dir_raw.unwrap_or_else(|| PathBuf::from("output")),
        );
        let output_root = match output_root_raw {
            Some(p) => resolve_rel(base_dir, p),
            None => output_dir.clone(),
        };
        let data_dir = resolve_rel(
            base_dir,
            data_dir_raw.unwrap_or_else(|| PathBuf::from("data")),
        );
        let cookies_file = match cookies_file_raw {
            Some(p) => resolve_rel(base_dir, p),
            None => data_dir.join("cookies.json"),
        };
        let session_db_file = match session_db_file_raw {
            Some(p) => resolve_rel(base_dir, p),
            None => data_dir.join("session.sqlite3"),
        };
        let download_queue_db = data_dir.join(&queue.db_name);
        let download_error_log_dir = data_dir.join(&queue.log_dir);
        Self {
            output_dir,
            output_root,
            data_dir,
            cookies_file,
            session_db_file,
            download_queue_db,
            download_error_log_dir,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpSettings {
    pub delay: f64,
    pub timeout: u64,
    pub retries: usize,
    pub retry_backoff: f64,
    pub request_timeout_seconds: u64,
    pub max_redirects: usize,
    pub max_response_size_mb: usize,
    pub max_assets_per_book: usize,
    pub impersonate: String,
    pub user_agent: Option<String>,
    pub accept: Option<String>,
    pub accept_encoding: Option<String>,
    pub accept_language: Option<String>,
    pub extra_headers: HashMap<String, String>,
}

impl Default for HttpSettings {
    fn default() -> Self {
        Self {
            delay: 0.5,
            timeout: 30,
            retries: 2,
            retry_backoff: 0.5,
            request_timeout_seconds: 600,
            max_redirects: 5,
            max_response_size_mb: 50,
            max_assets_per_book: 2000,
            impersonate: "chrome".to_owned(),
            user_agent: None,
            accept: None,
            accept_encoding: None,
            accept_language: None,
            extra_headers: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecuritySettings {
    pub environment: Environment,
    pub allowed_hosts: Vec<String>,
    pub max_request_size_mb: usize,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            environment: Environment::Development,
            allowed_hosts: vec![
                "localhost".to_owned(),
                "127.0.0.1".to_owned(),
                "::1".to_owned(),
            ],
            max_request_size_mb: 10,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSettings {
    pub enabled: bool,
    pub log_file: PathBuf,
    pub retention_days: u32,
    pub fsync_enabled: bool,
    pub hmac_key: Option<String>,
    pub hmac_key_file: Option<PathBuf>,
}

impl fmt::Debug for AuditSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuditSettings")
            .field("enabled", &self.enabled)
            .field("log_file", &self.log_file)
            .field("retention_days", &self.retention_days)
            .field("fsync_enabled", &self.fsync_enabled)
            .field("hmac_key", &self.hmac_key.as_ref().map(|_| "[REDACTED]"))
            .field("hmac_key_file", &self.hmac_key_file)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionSettings {
    pub encryption_key: Option<String>,
    pub encryption_key_file: Option<PathBuf>,
    pub old_encryption_keys: Vec<String>,
}

impl fmt::Debug for SessionSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionSettings")
            .field(
                "encryption_key",
                &self.encryption_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("encryption_key_file", &self.encryption_key_file)
            .field("old_encryption_keys_count", &self.old_encryption_keys.len())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggingSettings {
    pub level: String,
    pub json_logs: bool,
}

impl Default for LoggingSettings {
    fn default() -> Self {
        Self {
            level: "INFO".to_owned(),
            json_logs: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheSettings {
    pub books_maxsize: usize,
    pub books_ttl: u64,
    pub chapters_maxsize: usize,
    pub chapters_ttl: u64,
    pub search_maxsize: usize,
    pub search_ttl: u64,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            books_maxsize: 256,
            books_ttl: 3600,
            chapters_maxsize: 128,
            chapters_ttl: 1800,
            search_maxsize: 64,
            search_ttl: 300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueSettings {
    pub db_name: String,
    pub log_dir: String,
    pub poll_interval_seconds: f64,
    pub terminal_job_retention: usize,
    pub max_queued_jobs: usize,
    pub shutdown_timeout_seconds: f64,
}

impl Default for QueueSettings {
    fn default() -> Self {
        Self {
            db_name: "download_jobs.sqlite3".to_owned(),
            log_dir: "logs".to_owned(),
            poll_interval_seconds: 0.5,
            terminal_job_retention: 500,
            max_queued_jobs: 50,
            shutdown_timeout_seconds: 10.0,
        }
    }
}

/// Complete LyraBooks runtime configuration.
#[derive(Debug, Clone)]
pub struct LyraBooksConfig {
    pub server: ServerSettings,
    pub paths: PathSettings,
    pub http: HttpSettings,
    pub security: SecuritySettings,
    pub audit: AuditSettings,
    pub session: SessionSettings,
    pub logging: LoggingSettings,
    pub cache: CacheSettings,
    pub queue: QueueSettings,
    pub config_dir: PathBuf,
}

impl LyraBooksConfig {
    /// Load configuration from process env, `.env` (or `LYRABOOKS_ENV_FILE`), and OS `dirs::config_dir()`.
    pub fn load() -> LyraBooksResult<Self> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let config_dir = default_lyrabooks_config_dir();
        let env_file = std::env::var_os("LYRABOOKS_ENV_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| cwd.join(".env"));
        Self::load_with_paths(&cwd, Some(&env_file), &config_dir)
    }

    /// Load configuration using explicit base directory, optional `.env` path, and `config_dir`.
    pub fn load_with_paths(
        base_dir: &Path,
        env_file: Option<&Path>,
        config_dir: &Path,
    ) -> LyraBooksResult<Self> {
        let process_env: HashMap<String, String> = std::env::vars().collect();
        let dotenv_env = match env_file {
            Some(path) if path.is_file() => read_dotenv_map(path)?,
            _ => HashMap::new(),
        };
        Self::from_sources(&process_env, &dotenv_env, base_dir, config_dir)
    }

    /// Construct configuration from explicit environment maps (isolated for unit tests).
    pub fn from_sources(
        process_env: &HashMap<String, String>,
        dotenv_env: &HashMap<String, String>,
        base_dir: &Path,
        config_dir: &Path,
    ) -> LyraBooksResult<Self> {
        let lookup = EnvLookup::new(process_env, dotenv_env);

        let mut server = ServerSettings::default();
        if let Some(v) = lookup.get("server", "host", Some("HOST")) {
            server.host = v;
        }
        if let Some(v) = lookup.get("server", "port", Some("PORT")) {
            server.port = parse_u16("PORT", &v)?;
        }
        if let Some(v) = lookup.get("server", "base_url", Some("BASE_URL")) {
            server.base_url = v;
        }

        let mut security = SecuritySettings::default();
        if let Some(v) = lookup.get("security", "environment", Some("ENVIRONMENT")) {
            security.environment = Environment::from_str_lossy(&v).ok_or_else(|| {
                LyraBooksError::bad_request(format!("Invalid ENVIRONMENT value: {v}"))
            })?;
        }
        if let Some(v) = lookup.get("security", "allowed_hosts", Some("ALLOWED_HOSTS")) {
            security.allowed_hosts = parse_str_list(&v);
        } else if let Some(v) = lookup.get_short("LYRABOOKS_TRUSTED_HOSTS") {
            security.allowed_hosts = parse_str_list(&v);
        }
        if let Some(v) = lookup.get(
            "security",
            "max_request_size_mb",
            Some("MAX_REQUEST_SIZE_MB"),
        ) {
            security.max_request_size_mb = parse_usize("MAX_REQUEST_SIZE_MB", &v)?;
        }

        let mut http = HttpSettings::default();
        if let Some(v) = lookup.get("http", "delay", Some("REQUEST_DELAY")) {
            http.delay = parse_seconds("REQUEST_DELAY", &v)?.max(0.0);
        }
        if let Some(v) = lookup.get("http", "timeout", Some("REQUEST_TIMEOUT")) {
            http.timeout = parse_u64("REQUEST_TIMEOUT", &v)?.max(1);
        }
        if let Some(v) = lookup.get("http", "retries", Some("REQUEST_RETRIES")) {
            http.retries = parse_usize("REQUEST_RETRIES", &v)?;
        }
        if let Some(v) = lookup.get("http", "retry_backoff", Some("REQUEST_RETRY_BACKOFF")) {
            http.retry_backoff = parse_seconds("REQUEST_RETRY_BACKOFF", &v)?.max(0.0);
        }
        if std::time::Duration::try_from_secs_f64(http.retry_backoff * http.retries as f64).is_err()
        {
            return Err(LyraBooksError::bad_request(
                "REQUEST_RETRY_BACKOFF times REQUEST_RETRIES is too large",
            ));
        }
        if let Some(v) = lookup.get(
            "http",
            "request_timeout_seconds",
            Some("REQUEST_TIMEOUT_SECONDS"),
        ) {
            http.request_timeout_seconds = parse_u64("REQUEST_TIMEOUT_SECONDS", &v)?.max(1);
        }
        if let Some(v) = lookup.get("http", "max_redirects", None) {
            http.max_redirects = parse_usize("LYRABOOKS_HTTP__MAX_REDIRECTS", &v)?;
        }
        if let Some(v) = lookup.get("http", "max_response_size_mb", None) {
            http.max_response_size_mb =
                parse_usize("LYRABOOKS_HTTP__MAX_RESPONSE_SIZE_MB", &v)?.max(1);
        }
        if let Some(v) = lookup.get("http", "max_assets_per_book", None) {
            http.max_assets_per_book = parse_usize("LYRABOOKS_HTTP__MAX_ASSETS_PER_BOOK", &v)?;
        }
        // IMPERSONATE="" explicitly disables TLS impersonation for local mock tests.
        if let Some(v) = lookup.get_allow_empty("http", "impersonate", Some("IMPERSONATE")) {
            http.impersonate = v;
        }
        http.user_agent = lookup.get("http", "user_agent", Some("USER_AGENT"));
        http.accept = lookup.get("http", "accept", Some("ACCEPT"));
        http.accept_encoding = lookup.get("http", "accept_encoding", Some("ACCEPT_ENCODING"));
        http.accept_language = lookup.get("http", "accept_language", Some("ACCEPT_LANGUAGE"));
        if let Some(v) = lookup.get("http", "extra_headers", None)
            && let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&v)
        {
            http.extra_headers = map;
        }

        let mut queue = QueueSettings::default();
        if let Some(v) = lookup.get("queue", "db_name", None) {
            queue.db_name = v;
        }
        if let Some(v) = lookup.get("queue", "log_dir", None) {
            queue.log_dir = v;
        }
        if let Some(v) = lookup.get("queue", "poll_interval_seconds", None) {
            queue.poll_interval_seconds =
                parse_seconds("LYRABOOKS_QUEUE__POLL_INTERVAL_SECONDS", &v)?.max(0.05);
        }
        if let Some(v) = lookup.get("queue", "terminal_job_retention", None) {
            queue.terminal_job_retention =
                parse_usize("LYRABOOKS_QUEUE__TERMINAL_JOB_RETENTION", &v)?;
        }
        if let Some(v) = lookup.get("queue", "max_queued_jobs", None) {
            queue.max_queued_jobs = parse_usize("LYRABOOKS_QUEUE__MAX_QUEUED_JOBS", &v)?;
        }
        if let Some(v) = lookup.get("queue", "shutdown_timeout_seconds", None) {
            queue.shutdown_timeout_seconds =
                parse_seconds("LYRABOOKS_QUEUE__SHUTDOWN_TIMEOUT_SECONDS", &v)?.max(0.1);
        }

        let paths = PathSettings::from_raw(
            base_dir,
            lookup
                .get("paths", "output_dir", Some("OUTPUT_DIR"))
                .map(PathBuf::from),
            lookup
                .get("paths", "output_root", Some("OUTPUT_ROOT"))
                .map(PathBuf::from),
            lookup
                .get("paths", "data_dir", Some("DATA_DIR"))
                .map(PathBuf::from),
            lookup
                .get("paths", "cookies_file", Some("COOKIES_FILE"))
                .map(PathBuf::from),
            lookup
                .get("paths", "session_db_file", Some("SESSION_DB_FILE"))
                .map(PathBuf::from),
            &queue,
        );

        let audit_log_file = lookup
            .get("audit", "log_file", Some("AUDIT_LOG_FILE"))
            .map(|p| resolve_rel(base_dir, PathBuf::from(p)))
            .unwrap_or_else(|| paths.data_dir.join("audit.log"));

        let mut audit = AuditSettings {
            enabled: lookup
                .get("audit", "enabled", Some("AUDIT_ENABLED"))
                .map(|v| parse_bool("AUDIT_ENABLED", &v))
                .transpose()?
                .unwrap_or(true),
            log_file: audit_log_file,
            retention_days: lookup
                .get("audit", "retention_days", Some("AUDIT_RETENTION_DAYS"))
                .map(|v| parse_u32("AUDIT_RETENTION_DAYS", &v))
                .transpose()?
                .unwrap_or(365),
            fsync_enabled: lookup
                .get("audit", "fsync_enabled", Some("AUDIT_FSYNC_ENABLED"))
                .map(|v| parse_bool("AUDIT_FSYNC_ENABLED", &v))
                .transpose()?
                .unwrap_or(true),
            hmac_key: lookup.get("audit", "hmac_key", Some("AUDIT_HMAC_KEY")),
            hmac_key_file: lookup
                .get("audit", "hmac_key_file", None)
                .map(|p| resolve_rel(base_dir, PathBuf::from(p))),
        };

        let mut session = SessionSettings {
            encryption_key: lookup.get("session", "encryption_key", Some("SESSION_ENCRYPTION_KEY")),
            encryption_key_file: lookup
                .get("session", "encryption_key_file", None)
                .map(|p| resolve_rel(base_dir, PathBuf::from(p))),
            old_encryption_keys: lookup
                .get("session", "old_encryption_keys", None)
                .map(|v| parse_str_list(&v))
                .unwrap_or_default(),
        };

        let mut logging = LoggingSettings::default();
        if let Some(v) = lookup.get("logging", "level", Some("LOG_LEVEL")) {
            logging.level = v;
        }
        if let Some(v) = lookup.get("logging", "json_logs", None) {
            logging.json_logs = parse_bool("LYRABOOKS_LOGGING__JSON_LOGS", &v)?;
        }

        let mut cache = CacheSettings::default();
        if let Some(v) = lookup.get("cache", "books_maxsize", Some("CACHE_MAXSIZE_BOOKS")) {
            cache.books_maxsize = parse_usize("CACHE_MAXSIZE_BOOKS", &v)?;
        }
        if let Some(v) = lookup.get("cache", "books_ttl", Some("CACHE_TTL_BOOKS")) {
            cache.books_ttl = parse_u64("CACHE_TTL_BOOKS", &v)?;
        }
        if let Some(v) = lookup.get("cache", "chapters_maxsize", Some("CACHE_MAXSIZE_CHAPTERS")) {
            cache.chapters_maxsize = parse_usize("CACHE_MAXSIZE_CHAPTERS", &v)?;
        }
        if let Some(v) = lookup.get("cache", "chapters_ttl", Some("CACHE_TTL_CHAPTERS")) {
            cache.chapters_ttl = parse_u64("CACHE_TTL_CHAPTERS", &v)?;
        }
        if let Some(v) = lookup.get("cache", "search_maxsize", Some("CACHE_MAXSIZE_SEARCH")) {
            cache.search_maxsize = parse_usize("CACHE_MAXSIZE_SEARCH", &v)?;
        }
        if let Some(v) = lookup.get("cache", "search_ttl", Some("CACHE_TTL_SEARCH")) {
            cache.search_ttl = parse_u64("CACHE_TTL_SEARCH", &v)?;
        }

        // Resolve or fail-closed on session & audit keys depending on Environment.
        resolve_key_material(security.environment, config_dir, &mut session, &mut audit)?;

        Ok(Self {
            server,
            paths,
            http,
            security,
            audit,
            session,
            logging,
            cache,
            queue,
            config_dir: config_dir.to_path_buf(),
        })
    }

    /// Path to `preferences.json` inside `self.config_dir`.
    #[must_use]
    pub fn preferences_path(&self) -> PathBuf {
        self.config_dir.join("preferences.json")
    }
}

/// Persistent desktop user preferences stored in `config_dir/preferences.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPreferences {
    #[serde(default)]
    pub language: UiLanguage,
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output_dir: Option<PathBuf>,
    #[serde(default)]
    pub recent_searches: Vec<String>,
    #[serde(default = "default_format")]
    pub default_format: DownloadFormat,
    #[serde(default)]
    pub skip_images: bool,
}

fn default_format() -> DownloadFormat {
    DownloadFormat::Epub
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            language: UiLanguage::Es,
            theme: ThemeMode::System,
            last_output_dir: None,
            recent_searches: Vec::new(),
            default_format: DownloadFormat::Epub,
            skip_images: false,
        }
    }
}

impl DesktopPreferences {
    /// Load preferences from disk, returning defaults if the file does not exist yet.
    pub fn load(path: &Path) -> LyraBooksResult<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let mut prefs: Self = serde_json::from_str(&raw)?;
        prefs.recent_searches.truncate(MAX_RECENT_SEARCHES);
        Ok(prefs)
    }

    /// Persist preferences to `path`, securing directory `0700` and file `0600` on Unix.
    pub fn save(&self, path: &Path) -> LyraBooksResult<()> {
        if let Some(parent) = path.parent() {
            ensure_secure_dir(parent)?;
        }
        let mut normalized = self.clone();
        normalized.recent_searches.truncate(MAX_RECENT_SEARCHES);
        let json = serde_json::to_vec_pretty(&normalized)?;
        replace_file(path, &json, false)
    }

    /// Push a query into `recent_searches` (deduplicated, MRU-first, capped at 5).
    pub fn push_recent_search(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_searches.retain(|item| item != trimmed);
        self.recent_searches.insert(0, trimmed.to_owned());
        self.recent_searches.truncate(MAX_RECENT_SEARCHES);
    }

    /// Validate `dir` against `guard` and update `last_output_dir` if valid.
    pub fn set_validated_output_dir(
        &mut self,
        dir: &Path,
        guard: &crate::output::OutputGuard,
    ) -> LyraBooksResult<PathBuf> {
        let validated = guard.validate_output_dir(dir)?;
        self.last_output_dir = Some(validated.clone());
        Ok(validated)
    }
}

/// Resolve OS config directory (`dirs::config_dir()/lyrabooks`).
#[must_use]
pub fn default_lyrabooks_config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("lyrabooks")
}

fn resolve_key_material(
    env: Environment,
    config_dir: &Path,
    session: &mut SessionSettings,
    audit: &mut AuditSettings,
) -> LyraBooksResult<()> {
    // Session key resolution
    if session.encryption_key.is_none()
        && let Some(ref key_file) = session.encryption_key_file
    {
        if !key_file.is_file() {
            return Err(LyraBooksError::new(
                ErrorCode::InternalError,
                format!(
                    "Session encryption key file does not exist: {}",
                    key_file.display()
                ),
            ));
        }
        session.encryption_key = Some(fs::read_to_string(key_file)?.trim().to_owned());
    }

    if session.encryption_key.is_none() {
        if env.is_production() {
            return Err(LyraBooksError::new(
                ErrorCode::InternalError,
                "Production requires SESSION_ENCRYPTION_KEY / LYRABOOKS_SESSION__ENCRYPTION_KEY or LYRABOOKS_SESSION__ENCRYPTION_KEY_FILE",
            ));
        }
        let key_path = config_dir.join("session.key");
        session.encryption_key = Some(load_or_generate_key(&key_path, KeyKind::Session32)?);
    }

    // Audit HMAC key resolution
    if audit.hmac_key.is_none()
        && let Some(ref key_file) = audit.hmac_key_file
    {
        if !key_file.is_file() {
            return Err(LyraBooksError::new(
                ErrorCode::InternalError,
                format!("Audit HMAC key file does not exist: {}", key_file.display()),
            ));
        }
        audit.hmac_key = Some(fs::read_to_string(key_file)?.trim().to_owned());
    }

    if audit.hmac_key.is_none() {
        if env.is_production() {
            return Err(LyraBooksError::new(
                ErrorCode::InternalError,
                "Production requires AUDIT_HMAC_KEY / LYRABOOKS_AUDIT__HMAC_KEY or LYRABOOKS_AUDIT__HMAC_KEY_FILE",
            ));
        }
        let key_path = config_dir.join("audit-hmac.key");
        audit.hmac_key = Some(load_or_generate_key(&key_path, KeyKind::AuditHex64)?);
    }

    if let Some(ref hmac) = audit.hmac_key
        && hmac.len() < 64
    {
        return Err(LyraBooksError::new(
            ErrorCode::InternalError,
            "Audit HMAC key must contain at least 64 characters",
        ));
    }

    Ok(())
}

#[derive(Clone, Copy)]
enum KeyKind {
    Session32,
    AuditHex64,
}

fn load_or_generate_key(path: &Path, kind: KeyKind) -> LyraBooksResult<String> {
    if let Some(parent) = path.parent() {
        ensure_secure_dir(parent)?;
    }
    let key = if path.exists() {
        fs::read_to_string(path)?.trim().to_owned()
    } else {
        let generated = match kind {
            KeyKind::Session32 => {
                let mut raw = [0u8; 32];
                raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
                raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
                URL_SAFE_NO_PAD.encode(raw)
            }
            KeyKind::AuditHex64 => {
                format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
            }
        };
        fs::write(path, &generated)?;
        generated
    };
    set_mode_0600(path)?;
    Ok(key)
}

pub(crate) fn ensure_secure_dir(dir: &Path) -> LyraBooksResult<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn set_mode_0600(path: &Path) -> LyraBooksResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

fn read_dotenv_map(path: &Path) -> LyraBooksResult<HashMap<String, String>> {
    let mut map = HashMap::new();
    let iter = dotenvy::from_path_iter(path)
        .map_err(|e| LyraBooksError::bad_request(format!("Failed to parse .env file: {e}")))?;
    for item in iter {
        let (k, v) =
            item.map_err(|e| LyraBooksError::bad_request(format!("Invalid .env entry: {e}")))?;
        map.insert(k, v);
    }
    Ok(map)
}

struct EnvLookup {
    process: HashMap<String, String>,
    dotenv: HashMap<String, String>,
}

impl EnvLookup {
    fn new(process_env: &HashMap<String, String>, dotenv_env: &HashMap<String, String>) -> Self {
        Self {
            process: process_env
                .iter()
                .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
                .collect(),
            dotenv: dotenv_env
                .iter()
                .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
                .collect(),
        }
    }

    fn get(&self, group: &str, field: &str, short: Option<&str>) -> Option<String> {
        self.get_inner(group, field, short, false)
    }

    fn get_allow_empty(&self, group: &str, field: &str, short: Option<&str>) -> Option<String> {
        self.get_inner(group, field, short, true)
    }

    fn get_short(&self, short: &str) -> Option<String> {
        let key = short.to_ascii_uppercase();
        self.process
            .get(&key)
            .filter(|v| !v.is_empty())
            .or_else(|| self.dotenv.get(&key).filter(|v| !v.is_empty()))
            .cloned()
    }

    fn get_inner(
        &self,
        group: &str,
        field: &str,
        short: Option<&str>,
        allow_empty: bool,
    ) -> Option<String> {
        let prefixed = format!(
            "LYRABOOKS_{}__{}",
            group.to_ascii_uppercase(),
            field.to_ascii_uppercase()
        );
        let unprefixed = format!(
            "{}__{}",
            group.to_ascii_uppercase(),
            field.to_ascii_uppercase()
        );
        let short_key = short.map(str::to_ascii_uppercase);

        for map in [&self.process, &self.dotenv] {
            if let Some(v) = map.get(&prefixed)
                && (allow_empty || !v.is_empty())
            {
                return Some(v.clone());
            }
            if let Some(v) = map.get(&unprefixed)
                && (allow_empty || !v.is_empty())
            {
                return Some(v.clone());
            }
            if let Some(ref sk) = short_key
                && let Some(v) = map.get(sk)
                && (allow_empty || !v.is_empty())
            {
                return Some(v.clone());
            }
        }
        None
    }
}

fn resolve_rel(base_dir: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base_dir.join(path)
    }
}

fn parse_str_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[')
        && let Ok(list) = serde_json::from_str::<Vec<String>>(trimmed)
    {
        return list
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
    }
    trimmed
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

// Keep the previous snapshot intact until the entire replacement is ready.
pub(crate) fn replace_file(path: &Path, bytes: &[u8], sync: bool) -> LyraBooksResult<()> {
    use std::io::Write;
    let temp = path.with_file_name(format!(".{}.tmp", Uuid::new_v4()));
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut file = opts.create_new(true).write(true).open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        if sync {
            file.sync_all()?;
        }
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    Ok(result?)
}

fn parse_bool(name: &str, raw: &str) -> LyraBooksResult<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(LyraBooksError::bad_request(format!(
            "Invalid boolean for {name}"
        ))),
    }
}

fn parse_u16(name: &str, raw: &str) -> LyraBooksResult<u16> {
    raw.trim()
        .parse::<u16>()
        .map_err(|_| LyraBooksError::bad_request(format!("Invalid integer for {name}: {raw}")))
}

fn parse_u32(name: &str, raw: &str) -> LyraBooksResult<u32> {
    raw.trim()
        .parse::<u32>()
        .map_err(|_| LyraBooksError::bad_request(format!("Invalid integer for {name}: {raw}")))
}

fn parse_u64(name: &str, raw: &str) -> LyraBooksResult<u64> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| LyraBooksError::bad_request(format!("Invalid integer for {name}: {raw}")))
}

fn parse_usize(name: &str, raw: &str) -> LyraBooksResult<usize> {
    raw.trim()
        .parse::<usize>()
        .map_err(|_| LyraBooksError::bad_request(format!("Invalid integer for {name}: {raw}")))
}

fn parse_seconds(name: &str, raw: &str) -> LyraBooksResult<f64> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && std::time::Duration::try_from_secs_f64(v.max(0.0)).is_ok())
        .ok_or_else(|| LyraBooksError::bad_request(format!("Invalid duration for {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn env_precedence_and_legacy_short_names() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join("work");
        let cfg_dir = tmp.path().join("cfg");
        fs::create_dir_all(&base).unwrap();

        let mut dotenv = HashMap::new();
        dotenv.insert("BASE_URL".into(), "https://dotenv.example.com".into());
        dotenv.insert("OUTPUT_DIR".into(), "dotenv_out".into());
        dotenv.insert("REQUEST_DELAY".into(), "1.25".into());

        let mut proc_env = HashMap::new();
        proc_env.insert("OUTPUT_DIR".into(), "short_out".into());
        proc_env.insert(
            "LYRABOOKS_PATHS__OUTPUT_DIR".into(),
            "structured_out".into(),
        );
        proc_env.insert("IMPERSONATE".into(), "".into());

        let cfg = LyraBooksConfig::from_sources(&proc_env, &dotenv, &base, &cfg_dir).unwrap();
        assert_eq!(cfg.server.base_url, "https://dotenv.example.com");
        assert_eq!(cfg.paths.output_dir, base.join("structured_out"));
        assert_eq!(cfg.paths.output_root, base.join("structured_out"));
        assert!((cfg.http.delay - 1.25).abs() < f64::EPSILON);
        assert_eq!(cfg.http.impersonate, "");

        assert!(cfg_dir.join("session.key").exists());
        assert!(cfg_dir.join("audit-hmac.key").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&cfg_dir).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::metadata(cfg_dir.join("session.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn production_fails_closed_without_keys() {
        let tmp = TempDir::new().unwrap();
        let mut proc_env = HashMap::new();
        proc_env.insert("ENVIRONMENT".into(), "production".into());
        let err = LyraBooksConfig::from_sources(
            &proc_env,
            &HashMap::new(),
            tmp.path(),
            &tmp.path().join("cfg"),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InternalError);
    }

    #[test]
    fn load_with_paths_reads_dotenv_file() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join("workspace");
        let cfg_dir = tmp.path().join("cfg");
        fs::create_dir_all(&base).unwrap();
        let dotenv_path = base.join(".env");
        fs::write(
            &dotenv_path,
            "BASE_URL=https://custom.oreilly.test\nOUTPUT_DIR=./my_out\nAUDIT_ENABLED=false\n",
        )
        .unwrap();

        let cfg = LyraBooksConfig::load_with_paths(&base, Some(&dotenv_path), &cfg_dir).unwrap();
        assert_eq!(cfg.server.base_url, "https://custom.oreilly.test");
        assert_eq!(cfg.paths.output_dir, base.join("my_out"));
        assert!(!cfg.audit.enabled);
    }

    #[test]
    fn preferences_roundtrip_and_recent_searches_cap() {
        let tmp = TempDir::new().unwrap();
        let pref_path = tmp.path().join("cfg/preferences.json");
        let mut prefs = DesktopPreferences::load(&pref_path).unwrap();
        assert_eq!(prefs.language, UiLanguage::Es);
        for i in 1..=7 {
            prefs.push_recent_search(&format!("query-{i}"));
        }
        prefs.push_recent_search("query-5");
        prefs.save(&pref_path).unwrap();

        let loaded = DesktopPreferences::load(&pref_path).unwrap();
        assert_eq!(loaded.recent_searches.len(), 5);
        assert_eq!(loaded.recent_searches[0], "query-5");
        assert_eq!(loaded.recent_searches[1], "query-7");
    }

    #[test]
    fn rejects_invalid_durations_before_starting_workers() {
        let tmp = TempDir::new().unwrap();
        for (key, value) in [
            ("LYRABOOKS_QUEUE__POLL_INTERVAL_SECONDS", "inf"),
            ("LYRABOOKS_QUEUE__SHUTDOWN_TIMEOUT_SECONDS", "NaN"),
            ("REQUEST_DELAY", "1e30"),
            ("REQUEST_RETRY_BACKOFF", "NaN"),
        ] {
            let env = HashMap::from([(key.to_owned(), value.to_owned())]);
            let err = LyraBooksConfig::from_sources(&env, &HashMap::new(), tmp.path(), tmp.path())
                .unwrap_err();
            assert_eq!(err.code, crate::ErrorCode::BadRequest);
            assert!(err.message.contains(key));
        }
    }

    #[test]
    fn invalid_boolean_does_not_silently_disable_auditing() {
        let tmp = TempDir::new().unwrap();
        for key in [
            "AUDIT_ENABLED",
            "AUDIT_FSYNC_ENABLED",
            "LYRABOOKS_LOGGING__JSON_LOGS",
        ] {
            let env = HashMap::from([(key.to_owned(), "treu".to_owned())]);
            let err = LyraBooksConfig::from_sources(&env, &HashMap::new(), tmp.path(), tmp.path())
                .unwrap_err();
            assert_eq!(err.code, crate::ErrorCode::BadRequest);
            assert!(err.message.contains(key));
        }
    }

    #[test]
    fn preferences_replace_a_complete_snapshot_and_keep_the_previous_reader_valid() {
        use std::io::Read;
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("settings.json");
        let mut prefs = DesktopPreferences::default();
        prefs.save(&path).unwrap();
        let mut reader = fs::File::open(&path).unwrap();
        prefs.language = UiLanguage::En;
        prefs.save(&path).unwrap();
        let mut previous = String::new();
        reader.read_to_string(&mut previous).unwrap();
        assert_eq!(
            serde_json::from_str::<DesktopPreferences>(&previous)
                .unwrap()
                .language,
            UiLanguage::Es
        );
        assert_eq!(
            DesktopPreferences::load(&path).unwrap().language,
            UiLanguage::En
        );
        assert_eq!(tmp.path().read_dir().unwrap().count(), 1);
    }
}
