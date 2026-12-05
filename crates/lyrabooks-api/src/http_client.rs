//! O'Reilly HTTP client with SSRF/redirect validation, rate limiting,
//! transport-only retries, Akamai 403 classification, and `Set-Cookie` capture guard.

use crate::transport::{
    HttpMethod, ReqwestTransport, TransportError, TransportRequest, TransportResponse,
    UpstreamTransport, WreqTransport,
};
use chrono::{DateTime, NaiveDateTime, Utc};
use lyrabooks_core::{
    CookieRecord, ErrorCode, HttpSettings, LyraBooksConfig, LyraBooksError, LyraBooksResult,
    SessionStore, UrlValidatorConfig, validate_url_with_config,
};
use parking_lot::{Mutex, RwLock};
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use url::Url;

const CORE_ALLOWED_HOSTS: &[&str] = &["oreilly.com", "oreillystatic.com", "oreil.ly"];

/// Build the default upstream host allowlist from `CORE_ALLOWED_HOSTS` and `base_url`.
#[must_use]
pub fn default_allowed_hosts(base_url: &str) -> HashSet<String> {
    let mut hosts: HashSet<String> = CORE_ALLOWED_HOSTS.iter().map(|s| (*s).to_owned()).collect();
    if let Ok(parsed) = Url::parse(base_url)
        && let Some(host) = parsed.host_str()
    {
        let h = host.to_ascii_lowercase();
        if !h.is_empty() {
            if !h.starts_with("www.") {
                hosts.insert(format!("www.{h}"));
            }
            if !h.starts_with("cdn.") {
                hosts.insert(format!("cdn.{h}"));
            }
            hosts.insert(h);
        }
    }
    hosts
}

/// Builder for [`OreillyHttpClient`].
pub struct OreillyHttpClientBuilder {
    base_url: String,
    http: HttpSettings,
    session_store: Arc<SessionStore>,
    transport: Option<Arc<dyn UpstreamTransport>>,
    allowed_hosts: Option<HashSet<String>>,
    allow_loopback_for_tests: bool,
    resolve_dns: bool,
}

impl OreillyHttpClientBuilder {
    /// Override the upstream transport (e.g. `ReqwestTransport` or a mock).
    #[must_use]
    pub fn transport(mut self, transport: Arc<dyn UpstreamTransport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Override the allowed upstream hostnames (suffix-matched).
    #[must_use]
    pub fn allowed_hosts<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_hosts = Some(
            hosts
                .into_iter()
                .map(|s| s.into().trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
        );
        self
    }

    /// Explicitly permit loopback hosts (`127.0.0.1`, `localhost`, `::1`) for local
    /// `wiremock`/`axum` integration tests. Production defaults to `false`.
    #[must_use]
    pub fn allow_loopback_for_tests(mut self, allow: bool) -> Self {
        self.allow_loopback_for_tests = allow;
        self
    }

    /// Toggle DNS resolution in URL SSRF validation (default `true`).
    #[must_use]
    pub fn resolve_dns(mut self, resolve: bool) -> Self {
        self.resolve_dns = resolve;
        self
    }

    /// Build the [`OreillyHttpClient`] and load non-expired cookies from [`SessionStore`].
    pub fn build(self) -> LyraBooksResult<OreillyHttpClient> {
        let timeout = Duration::from_secs(self.http.timeout.max(1));
        let impersonating = !self.http.impersonate.trim().is_empty();

        let transport: Arc<dyn UpstreamTransport> = match self.transport {
            Some(t) => t,
            None if impersonating => Arc::new(WreqTransport::new(&self.http.impersonate, timeout)?),
            None => Arc::new(ReqwestTransport::new(timeout)?),
        };

        let allowed_hosts = self
            .allowed_hosts
            .unwrap_or_else(|| default_allowed_hosts(&self.base_url));

        let url_validator = UrlValidatorConfig {
            allowed_hosts,
            allow_loopback_for_tests: self.allow_loopback_for_tests,
            resolve_dns: self.resolve_dns,
        };

        let cookies = self.session_store.load_cookie_records(true)?;

        Ok(OreillyHttpClient {
            base_url: self.base_url.trim_end_matches('/').to_owned(),
            http: self.http,
            impersonating,
            session_store: self.session_store,
            transport,
            url_validator,
            cookies: RwLock::new(cookies),
            rate_next_slot: Mutex::new(None),
        })
    }
}

/// Async O'Reilly HTTP client with SSRF protection, safe manual redirects,
/// atomic rate limiting, Akamai 403 classification, and cookie persistence.
pub struct OreillyHttpClient {
    base_url: String,
    http: HttpSettings,
    impersonating: bool,
    session_store: Arc<SessionStore>,
    transport: Arc<dyn UpstreamTransport>,
    url_validator: UrlValidatorConfig,
    cookies: RwLock<Vec<CookieRecord>>,
    rate_next_slot: Mutex<Option<Instant>>,
}

impl fmt::Debug for OreillyHttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cookie_count = self.cookies.read().len();
        f.debug_struct("OreillyHttpClient")
            .field("base_url", &self.base_url)
            .field("impersonating", &self.impersonating)
            .field("cookie_count", &cookie_count)
            .field(
                "allow_loopback_for_tests",
                &self.url_validator.allow_loopback_for_tests,
            )
            .finish()
    }
}

impl OreillyHttpClient {
    /// Construct a production client from `config` and `session_store`.
    /// Uses `WreqTransport` whenever `config.http.impersonate` is non-empty.
    pub fn new(
        config: &LyraBooksConfig,
        session_store: Arc<SessionStore>,
    ) -> LyraBooksResult<Self> {
        Self::builder(config, session_store).build()
    }

    /// Start building an [`OreillyHttpClient`] with explicit overrides (e.g. for tests).
    #[must_use]
    pub fn builder(
        config: &LyraBooksConfig,
        session_store: Arc<SessionStore>,
    ) -> OreillyHttpClientBuilder {
        OreillyHttpClientBuilder {
            base_url: config.server.base_url.clone(),
            http: config.http.clone(),
            session_store,
            transport: None,
            allowed_hosts: None,
            allow_loopback_for_tests: false,
            resolve_dns: true,
        }
    }

    /// Base URL configured for relative endpoint resolution.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Access the underlying [`SessionStore`].
    #[must_use]
    pub fn session_store(&self) -> &Arc<SessionStore> {
        &self.session_store
    }

    /// Access the [`UrlValidatorConfig`] used to validate requests and redirects.
    #[must_use]
    pub fn url_validator(&self) -> &UrlValidatorConfig {
        &self.url_validator
    }

    /// Validate a URL against the configured SSRF allowlist.
    pub fn validate_url(&self, url: &str) -> LyraBooksResult<Url> {
        validate_url_with_config(url, &self.url_validator)
    }

    /// Reload active non-expired cookies from [`SessionStore`] into memory.
    pub fn reload_cookies(&self) -> LyraBooksResult<()> {
        let loaded = self.session_store.get_cookie_records()?;
        *self.cookies.write() = loaded;
        Ok(())
    }

    /// Return a cloned snapshot of active in-memory cookie records (`Debug` redacts values).
    #[must_use]
    pub fn cookie_records(&self) -> Vec<CookieRecord> {
        self.cookies.read().clone()
    }

    /// Return the value of a single non-expired cookie by name if present.
    #[must_use]
    pub fn cookie_value(&self, name: &str) -> Option<String> {
        let now = Utc::now().timestamp();
        self.cookies
            .read()
            .iter()
            .find(|c| c.name == name && c.expires.is_none_or(|exp| exp > now))
            .map(|c| c.value.clone())
    }

    /// True if a non-expired `orm-jwt` or `orm-rt` session cookie is present.
    #[must_use]
    pub fn has_session_cookie(&self) -> bool {
        let now = Utc::now().timestamp();
        self.cookies.read().iter().any(|c| {
            (c.name == "orm-jwt" || c.name == "orm-rt")
                && !c.value.is_empty()
                && c.expires.is_none_or(|exp| exp > now)
        })
    }

    /// True if a non-expired `orm-rt` refresh cookie is present.
    #[must_use]
    pub fn has_refresh_cookie(&self) -> bool {
        let now = Utc::now().timestamp();
        self.cookies.read().iter().any(|c| {
            c.name == "orm-rt" && !c.value.is_empty() && c.expires.is_none_or(|exp| exp > now)
        })
    }

    /// Resolve a relative path against `base_url`, or validate/keep an absolute HTTP(S) URL.
    pub fn resolve_url(&self, raw: &str) -> LyraBooksResult<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(LyraBooksError::bad_request("URL cannot be empty"));
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Ok(trimmed.to_owned());
        }
        if trimmed.contains("://") {
            return Ok(trimmed.to_owned());
        }
        let base = format!("{}/", self.base_url);
        let joined = Url::parse(&base)
            .and_then(|b| b.join(trimmed.trim_start_matches('/')))
            .map_err(|e| {
                LyraBooksError::bad_request(format!("Invalid relative URL '{trimmed}': {e}"))
            })?;
        Ok(joined.into())
    }

    /// Perform an HTTP `GET` request (returning the raw [`TransportResponse`] even on non-200
    /// statuses, after enforcing URL validation, size limits, and `Set-Cookie` capture guard).
    pub async fn get(
        &self,
        url: &str,
        allow_redirects: bool,
    ) -> LyraBooksResult<TransportResponse> {
        let resolved = self.resolve_url(url)?;
        self.validate_url(&resolved)?;

        let max_retries = self.http.retries;
        let backoff = self.http.retry_backoff.max(0.0);
        let mut attempt = 0usize;

        loop {
            let outcome = if allow_redirects {
                self.get_with_safe_redirects(&resolved).await
            } else {
                self.execute_single_get(&resolved).await
            };

            match outcome {
                Ok(resp) => return Ok(resp),
                Err(ClientOpError::Transport(terr))
                    if terr.is_retryable() && attempt < max_retries =>
                {
                    attempt += 1;
                    let delay = Duration::from_secs_f64(backoff * attempt as f64);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
                Err(ClientOpError::Transport(terr)) => return Err(terr.into()),
                Err(ClientOpError::Domain(derr)) => return Err(derr),
            }
        }
    }

    /// Perform an HTTP `GET`, classify 403/HTTP errors, and deserialize JSON body.
    pub async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        allow_redirects: bool,
    ) -> LyraBooksResult<T> {
        let resp = self.get(url, allow_redirects).await?;
        self.ensure_success(&resp)?;
        resp.json()
    }

    /// Perform an HTTP `GET`, classify 403/HTTP errors, and return UTF-8 text.
    pub async fn get_text(&self, url: &str, allow_redirects: bool) -> LyraBooksResult<String> {
        let resp = self.get(url, allow_redirects).await?;
        self.ensure_success(&resp)?;
        Ok(resp.text())
    }

    /// Perform an HTTP `GET`, classify 403/HTTP errors, and return raw bytes.
    pub async fn get_bytes(
        &self,
        url: &str,
        allow_redirects: bool,
    ) -> LyraBooksResult<bytes::Bytes> {
        let resp = self.get(url, allow_redirects).await?;
        self.ensure_success(&resp)?;
        Ok(resp.body)
    }

    /// Classify HTTP 403 (exact 3-way order) and other `>= 400` status codes.
    pub fn ensure_success(&self, resp: &TransportResponse) -> LyraBooksResult<()> {
        if resp.status == 403 {
            if !self.has_session_cookie() {
                return Err(LyraBooksError::auth_required(
                    "Not authenticated. Copy your O'Reilly cookies, including orm-jwt, from your browser and save them again.",
                ));
            }
            if is_anti_bot_block(resp) {
                return Err(LyraBooksError::upstream_blocked(
                    "O'Reilly is temporarily blocking requests from this app. Wait a few minutes before trying again; your session is not the problem.",
                ));
            }
            return Err(LyraBooksError::session_rejected(
                "O'Reilly rejected the session. Copy fresh cookies from your browser and save them again.",
            ));
        }

        if resp.status >= 400 {
            return Err(LyraBooksError::new(
                ErrorCode::DownloadFailed,
                format!("HTTP {} fetching {}", resp.status, resp.url),
            )
            .with_details(serde_json::json!({ "status": resp.status })));
        }

        Ok(())
    }

    async fn wait_rate_limit(&self) {
        let delay = Duration::from_secs_f64(self.http.delay.max(0.0));
        if delay.is_zero() {
            return;
        }
        let sleep_dur = {
            let mut next_slot = self.rate_next_slot.lock();
            let now = Instant::now();
            match *next_slot {
                Some(scheduled) if scheduled > now => {
                    let wait = scheduled - now;
                    *next_slot = Some(scheduled + delay);
                    wait
                }
                _ => {
                    *next_slot = Some(now + delay);
                    Duration::ZERO
                }
            }
        };
        if !sleep_dur.is_zero() {
            tokio::time::sleep(sleep_dur).await;
        }
    }

    async fn execute_single_get(&self, url: &str) -> Result<TransportResponse, ClientOpError> {
        let parsed = self.validate_url(url).map_err(ClientOpError::Domain)?;
        self.wait_rate_limit().await;

        let req = self.build_request(HttpMethod::Get, &parsed);
        let resp = self
            .transport
            .request(req)
            .await
            .map_err(ClientOpError::Transport)?;

        self.enforce_response_limit(&resp)
            .map_err(ClientOpError::Domain)?;
        self.capture_response_cookies(&resp)
            .map_err(ClientOpError::Domain)?;
        Ok(resp)
    }

    async fn get_with_safe_redirects(
        &self,
        initial_url: &str,
    ) -> Result<TransportResponse, ClientOpError> {
        let mut current = initial_url.to_owned();
        let mut seen: HashSet<String> = HashSet::new();
        let mut redirect_count = 0usize;
        let max_redirects = self.http.max_redirects;

        loop {
            if !seen.insert(current.clone()) {
                return Err(ClientOpError::Domain(LyraBooksError::bad_request(format!(
                    "Redirect loop detected for URL: {current}"
                ))));
            }

            let parsed = self.validate_url(&current).map_err(|e| {
                if current == initial_url {
                    ClientOpError::Domain(e)
                } else {
                    ClientOpError::Domain(LyraBooksError::bad_request(format!(
                        "Blocked unsafe redirect URL: {current} ({})",
                        e.message
                    )))
                }
            })?;

            self.wait_rate_limit().await;
            let req = self.build_request(HttpMethod::Get, &parsed);
            let resp = self
                .transport
                .request(req)
                .await
                .map_err(ClientOpError::Transport)?;

            self.enforce_response_limit(&resp)
                .map_err(ClientOpError::Domain)?;
            self.capture_response_cookies(&resp)
                .map_err(ClientOpError::Domain)?;

            if !matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                return Ok(resp);
            }

            let Some(location) = resp
                .header("location")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(resp);
            };

            redirect_count += 1;
            if redirect_count > max_redirects {
                return Err(ClientOpError::Domain(LyraBooksError::bad_request(format!(
                    "Redirect limit exceeded ({max_redirects})"
                ))));
            }

            let next_url = parsed
                .join(location)
                .map_err(|e| {
                    ClientOpError::Domain(LyraBooksError::bad_request(format!(
                        "Invalid redirect Location '{location}': {e}"
                    )))
                })?
                .to_string();

            // Validate immediately so disallowed redirect destinations fail closed before any follow.
            self.validate_url(&next_url).map_err(|e| {
                ClientOpError::Domain(LyraBooksError::bad_request(format!(
                    "Blocked unsafe redirect URL: {next_url} ({})",
                    e.message
                )))
            })?;

            current = next_url;
        }
    }

    fn build_request(&self, method: HttpMethod, parsed: &Url) -> TransportRequest {
        let mut headers = Vec::new();

        if !self.impersonating
            && let Some(ref ua) = self.http.user_agent
        {
            headers.push(("User-Agent".to_owned(), ua.clone()));
        }
        if let Some(ref accept) = self.http.accept {
            headers.push(("Accept".to_owned(), accept.clone()));
        }
        if let Some(ref accept_lang) = self.http.accept_language {
            headers.push(("Accept-Language".to_owned(), accept_lang.clone()));
        }
        for (k, v) in &self.http.extra_headers {
            if self.impersonating && k.eq_ignore_ascii_case("user-agent") {
                continue;
            }
            headers.push((k.clone(), v.clone()));
        }

        if let Some(cookie_header) = self.build_cookie_header(parsed) {
            headers.push(("Cookie".to_owned(), cookie_header));
        }

        let max_bytes = self.max_response_bytes();
        TransportRequest {
            method,
            url: parsed.to_string(),
            headers,
            body: None,
            timeout: Duration::from_secs(self.http.timeout.max(1)),
            max_response_bytes: Some(max_bytes),
        }
    }

    fn build_cookie_header(&self, url: &Url) -> Option<String> {
        let req_host = url.host_str()?.to_ascii_lowercase();
        let req_scheme = url.scheme().to_ascii_lowercase();
        let req_path = if url.path().is_empty() {
            "/"
        } else {
            url.path()
        };
        let now = Utc::now().timestamp();

        let guard = self.cookies.read();
        let mut seen_names: HashSet<&str> = HashSet::new();
        let mut pairs: Vec<String> = Vec::new();

        for c in guard.iter() {
            if c.expires.is_some_and(|exp| exp <= now) {
                continue;
            }
            if c.secure && req_scheme != "https" {
                continue;
            }
            if let Some(ref dom) = c.domain {
                let d = dom.trim_start_matches('.').to_ascii_lowercase();
                if !d.is_empty() && req_host != d && !req_host.ends_with(&format!(".{d}")) {
                    continue;
                }
            }
            if !c.path.is_empty() && c.path != "/" && !req_path.starts_with(&c.path) {
                continue;
            }
            if seen_names.insert(c.name.as_str()) {
                pairs.push(format!("{}={}", c.name, c.value));
            }
        }

        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    fn max_response_bytes(&self) -> usize {
        self.http
            .max_response_size_mb
            .max(1)
            .saturating_mul(1024 * 1024)
    }

    fn enforce_response_limit(&self, resp: &TransportResponse) -> LyraBooksResult<()> {
        let max_bytes = self.max_response_bytes();
        if let Some(declared) = resp
            .header("content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
            && declared > max_bytes
        {
            return Err(LyraBooksError::bad_request(
                "Upstream response exceeds configured size limit",
            ));
        }
        if resp.body.len() > max_bytes {
            return Err(LyraBooksError::bad_request(
                "Upstream response exceeds configured size limit",
            ));
        }
        Ok(())
    }

    fn capture_response_cookies(&self, resp: &TransportResponse) -> LyraBooksResult<()> {
        let set_cookies = resp.headers_all("set-cookie");
        if set_cookies.is_empty() {
            return Ok(());
        }

        let captured: Vec<CookieRecord> = set_cookies
            .into_iter()
            .filter_map(parse_set_cookie_header)
            .collect();
        if captured.is_empty() {
            return Ok(());
        }

        // Capture guard: NEVER persist Akamai-only `_abck`/`bm_*` into an empty store.
        // Only merge captured Set-Cookies while `orm-jwt` or `orm-rt` exists in the store.
        if !self.session_store.has_session_cookies()? {
            return Ok(());
        }

        match self.session_store.merge_set_cookies(&captured) {
            Ok(true) => self.reload_cookies()?,
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(error = %err, "Failed to persist refreshed cookies");
            }
        }
        Ok(())
    }
}

enum ClientOpError {
    Transport(TransportError),
    Domain(LyraBooksError),
}

fn is_anti_bot_block(resp: &TransportResponse) -> bool {
    let ct = resp
        .header("content-type")
        .unwrap_or("")
        .to_ascii_lowercase();
    if !ct.contains("text/html") {
        return false;
    }
    let body_text = String::from_utf8_lossy(&resp.body);
    let prefix: String = body_text.chars().take(2000).collect();
    prefix.to_ascii_lowercase().contains("access denied")
}

/// Parse a `Set-Cookie` header string into a [`CookieRecord`].
#[must_use]
pub fn parse_set_cookie_header(raw: &str) -> Option<CookieRecord> {
    let mut parts = raw.split(';');
    let name_val = parts.next()?.trim();
    let (name_raw, value_raw) = name_val.split_once('=')?;
    let name = name_raw.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    let value = value_raw.trim().to_owned();

    let mut domain: Option<String> = None;
    let mut path = "/".to_owned();
    let mut secure = false;
    let mut http_only = false;
    let mut expires: Option<i64> = None;
    let mut max_age: Option<i64> = None;
    let mut same_site: Option<String> = None;

    for attr in parts {
        let trimmed = attr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let k_low = k.trim().to_ascii_lowercase();
            let v_trim = v.trim();
            match k_low.as_str() {
                "domain" => {
                    let dom = v_trim.to_ascii_lowercase();
                    if !dom.is_empty() {
                        domain = Some(dom);
                    }
                }
                "path" => {
                    if !v_trim.is_empty() {
                        path = v_trim.to_owned();
                    }
                }
                "max-age" => {
                    if let Ok(secs) = v_trim.parse::<i64>() {
                        max_age = Some(if secs <= 0 {
                            0
                        } else {
                            Utc::now().timestamp().saturating_add(secs)
                        });
                    }
                }
                "expires" => {
                    expires = parse_http_date(v_trim);
                }
                "samesite" if !v_trim.is_empty() => {
                    same_site = Some(v_trim.to_owned());
                }
                _ => {}
            }
        } else {
            let flag = trimmed.to_ascii_lowercase();
            match flag.as_str() {
                "secure" => secure = true,
                "httponly" => http_only = true,
                _ => {}
            }
        }
    }

    Some(CookieRecord {
        name,
        value,
        domain,
        path,
        secure,
        http_only,
        expires: max_age.or(expires),
        same_site,
    })
}

fn parse_http_date(raw: &str) -> Option<i64> {
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw) {
        return Some(dt.timestamp());
    }
    let normalized = raw.replace("GMT", "+0000").replace("UTC", "+0000");
    if let Ok(dt) = DateTime::parse_from_rfc2822(&normalized) {
        return Some(dt.timestamp());
    }
    for fmt in [
        "%a, %d %b %Y %H:%M:%S GMT",
        "%a, %d-%b-%Y %H:%M:%S GMT",
        "%a %b %e %H:%M:%S %Y",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(raw, fmt) {
            return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).timestamp());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_set_cookie_attributes() {
        let rec = parse_set_cookie_header(
            "orm-jwt=tok=123; Domain=.oreilly.com; Path=/api; Secure; HttpOnly; SameSite=Lax; Max-Age=3600",
        )
        .unwrap();
        assert_eq!(rec.name, "orm-jwt");
        assert_eq!(rec.value, "tok=123");
        assert_eq!(rec.domain.as_deref(), Some(".oreilly.com"));
        assert_eq!(rec.path, "/api");
        assert!(rec.secure);
        assert!(rec.http_only);
        assert_eq!(rec.same_site.as_deref(), Some("Lax"));
        assert!(rec.expires.unwrap() > Utc::now().timestamp());
    }

    #[test]
    fn parse_set_cookie_expired_max_age_zero() {
        let rec = parse_set_cookie_header("orm-jwt=gone; Max-Age=0; Path=/").unwrap();
        assert_eq!(rec.expires, Some(0));
    }

    #[test]
    fn default_allowlist_includes_core_and_base_variants() {
        let hosts = default_allowed_hosts("https://learning.oreilly.com");
        assert!(hosts.contains("oreilly.com"));
        assert!(hosts.contains("oreillystatic.com"));
        assert!(hosts.contains("oreil.ly"));
        assert!(hosts.contains("learning.oreilly.com"));
        assert!(hosts.contains("www.learning.oreilly.com"));
        assert!(hosts.contains("cdn.learning.oreilly.com"));
    }
}
