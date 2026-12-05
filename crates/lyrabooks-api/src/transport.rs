//! Upstream HTTP transport abstraction with browser TLS/HTTP2 impersonation (`wreq`)
//! and a plain `reqwest` transport for explicit `impersonate = ""` overrides and local mock tests.

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use lyrabooks_core::{ErrorCode, LyraBooksError, LyraBooksResult};
use serde::de::DeserializeOwned;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;
use wreq_util::{Emulation, Profile};

/// HTTP method supported by [`UpstreamTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
    Head,
}

impl HttpMethod {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
        }
    }
}

/// Outbound HTTP request passed to [`UpstreamTransport::request`].
#[derive(Clone)]
pub struct TransportRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Bytes>,
    pub timeout: Duration,
    pub max_response_bytes: Option<usize>,
}

impl TransportRequest {
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(30),
            max_response_bytes: None,
        }
    }
}

impl fmt::Debug for TransportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                if is_sensitive_header(k) {
                    (k.as_str(), "[REDACTED]")
                } else {
                    (k.as_str(), v.as_str())
                }
            })
            .collect();
        f.debug_struct("TransportRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &redacted_headers)
            .field("body_len", &self.body.as_ref().map(Bytes::len))
            .field("timeout", &self.timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

/// Inbound HTTP response returned by [`UpstreamTransport::request`].
#[derive(Clone)]
pub struct TransportResponse {
    pub status: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl TransportResponse {
    /// Return the first header value matching `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Return all header values matching `name` (case-insensitive).
    #[must_use]
    pub fn headers_all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// Decode response body as UTF-8 text (lossy on invalid byte sequences).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Deserialize response body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> LyraBooksResult<T> {
        serde_json::from_slice(&self.body)
            .map_err(|e| LyraBooksError::bad_request(format!("Invalid JSON response: {e}")))
    }
}

impl fmt::Debug for TransportResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                if is_sensitive_header(k) {
                    (k.as_str(), "[REDACTED]")
                } else {
                    (k.as_str(), v.as_str())
                }
            })
            .collect();
        f.debug_struct("TransportResponse")
            .field("status", &self.status)
            .field("url", &self.url)
            .field("headers", &redacted_headers)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Transport-level failure returned by [`UpstreamTransport::request`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum TransportError {
    #[error("request timed out: {0}")]
    Timeout(String),
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("transport error: {0}")]
    Request(String),
    #[error("upstream response exceeds configured size limit: {0}")]
    ResponseTooLarge(String),
}

impl TransportError {
    /// Whether this error is a transient transport failure safe to retry.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Timeout(_) | Self::Connect(_) | Self::Request(_))
    }
}

impl From<TransportError> for LyraBooksError {
    fn from(err: TransportError) -> Self {
        match &err {
            TransportError::Timeout(msg) => Self::timeout(msg),
            TransportError::Connect(msg) | TransportError::Request(msg) => Self::network(msg),
            TransportError::ResponseTooLarge(_) => {
                Self::new(ErrorCode::BadRequest, err.to_string())
            }
        }
    }
}

/// Async HTTP transport interface abstracting over TLS-fingerprinted `wreq` and plain `reqwest`.
#[async_trait]
pub trait UpstreamTransport: Send + Sync {
    async fn request(&self, req: TransportRequest) -> Result<TransportResponse, TransportError>;
}

/// Browser TLS/HTTP2-impersonating transport backed by `wreq` + `wreq-util`.
///
/// Mandatory in default/production builds whenever `impersonate` is non-empty so
/// Akamai's TLS/HTTP2 fingerprint validation matches the browser profile.
pub struct WreqTransport {
    client: wreq::Client,
    impersonate: String,
}

impl fmt::Debug for WreqTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WreqTransport")
            .field("impersonate", &self.impersonate)
            .finish()
    }
}

impl WreqTransport {
    /// Construct a `WreqTransport` with the specified `impersonate` profile
    /// (e.g. `"chrome"`, `"chrome131"`, `"chrome136"`, `"firefox"`, `"safari"`, `"edge"`).
    pub fn new(impersonate: &str, timeout: Duration) -> LyraBooksResult<Self> {
        let emulation = resolve_emulation(impersonate);
        let client = wreq::Client::builder()
            .emulation(emulation)
            .redirect(wreq::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|e| {
                LyraBooksError::new(
                    ErrorCode::InternalError,
                    format!("Failed to initialize wreq browser transport: {e}"),
                )
            })?;
        Ok(Self {
            client,
            impersonate: impersonate.to_owned(),
        })
    }
}

#[async_trait]
impl UpstreamTransport for WreqTransport {
    async fn request(&self, req: TransportRequest) -> Result<TransportResponse, TransportError> {
        let method = match req.method {
            HttpMethod::Get => wreq::Method::GET,
            HttpMethod::Post => wreq::Method::POST,
            HttpMethod::Put => wreq::Method::PUT,
            HttpMethod::Delete => wreq::Method::DELETE,
            HttpMethod::Head => wreq::Method::HEAD,
        };

        let mut builder = self.client.request(method, &req.url).timeout(req.timeout);
        let mut header_map = wreq::header::HeaderMap::new();

        for (name, value) in &req.headers {
            let lower = name.to_ascii_lowercase();
            // Never inject a competing User-Agent or hop-by-hop headers when
            // browser TLS/HTTP2 impersonation is active.
            if matches!(
                lower.as_str(),
                "host" | "connection" | "accept-encoding" | "content-length" | "user-agent"
            ) {
                continue;
            }
            let Ok(hname) = wreq::header::HeaderName::from_str(name) else {
                continue;
            };
            let Ok(hval) = wreq::header::HeaderValue::from_str(value) else {
                continue;
            };
            header_map.append(hname, hval);
        }

        if !header_map.is_empty() {
            builder = builder.headers(header_map);
        }
        if let Some(body) = req.body {
            builder = builder.body(body);
        }

        let resp = builder.send().await.map_err(map_wreq_error)?;
        let status = resp.status().as_u16();
        let final_url = resp.uri().to_string();

        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|s| (k.as_str().to_owned(), s.to_owned()))
            })
            .collect();

        if let Some(max_bytes) = req.max_response_bytes {
            if let Some(declared) = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                && declared > max_bytes
            {
                return Err(TransportError::ResponseTooLarge(format!(
                    "declared Content-Length {declared} exceeds {max_bytes} bytes"
                )));
            }
            if let Some(hint) = resp.content_length()
                && hint > max_bytes as u64
            {
                return Err(TransportError::ResponseTooLarge(format!(
                    "response size hint {hint} exceeds {max_bytes} bytes"
                )));
            }
        }

        let body = resp.bytes().await.map_err(map_wreq_error)?;
        if let Some(max_bytes) = req.max_response_bytes
            && body.len() > max_bytes
        {
            return Err(TransportError::ResponseTooLarge(format!(
                "response body {} exceeds {max_bytes} bytes",
                body.len()
            )));
        }

        Ok(TransportResponse {
            status,
            url: final_url,
            headers,
            body,
        })
    }
}

/// Plain HTTP transport backed by `reqwest` (`rustls`), used ONLY when
/// `IMPERSONATE=""` is explicitly configured or in local mock HTTP tests.
#[derive(Debug)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new(timeout: Duration) -> LyraBooksResult<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|e| {
                LyraBooksError::new(
                    ErrorCode::InternalError,
                    format!("Failed to initialize reqwest transport: {e}"),
                )
            })?;
        Ok(Self { client })
    }
}

#[async_trait]
impl UpstreamTransport for ReqwestTransport {
    async fn request(&self, req: TransportRequest) -> Result<TransportResponse, TransportError> {
        let method = match req.method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
            HttpMethod::Put => reqwest::Method::PUT,
            HttpMethod::Delete => reqwest::Method::DELETE,
            HttpMethod::Head => reqwest::Method::HEAD,
        };

        let mut builder = self.client.request(method, &req.url).timeout(req.timeout);
        let mut header_map = reqwest::header::HeaderMap::new();

        for (name, value) in &req.headers {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host" | "connection" | "accept-encoding" | "content-length"
            ) {
                continue;
            }
            let Ok(hname) = reqwest::header::HeaderName::from_str(name) else {
                continue;
            };
            let Ok(hval) = reqwest::header::HeaderValue::from_str(value) else {
                continue;
            };
            header_map.append(hname, hval);
        }

        if !header_map.is_empty() {
            builder = builder.headers(header_map);
        }
        if let Some(body) = req.body {
            builder = builder.body(body);
        }

        let mut resp = builder.send().await.map_err(map_reqwest_error)?;
        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();

        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|s| (k.as_str().to_owned(), s.to_owned()))
            })
            .collect();

        if let Some(max_bytes) = req.max_response_bytes
            && let Some(declared) = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            && declared > max_bytes
        {
            return Err(TransportError::ResponseTooLarge(format!(
                "declared Content-Length {declared} exceeds {max_bytes} bytes"
            )));
        }

        let mut buf = BytesMut::new();
        while let Some(chunk) = resp.chunk().await.map_err(map_reqwest_error)? {
            if let Some(max_bytes) = req.max_response_bytes
                && buf.len().saturating_add(chunk.len()) > max_bytes
            {
                return Err(TransportError::ResponseTooLarge(format!(
                    "response body exceeds {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&chunk);
        }

        Ok(TransportResponse {
            status,
            url: final_url,
            headers,
            body: buf.freeze(),
        })
    }
}

fn map_wreq_error(err: wreq::Error) -> TransportError {
    if err.is_timeout() {
        TransportError::Timeout(err.to_string())
    } else if err.is_connect() || err.is_dns() {
        TransportError::Connect(err.to_string())
    } else {
        TransportError::Request(err.to_string())
    }
}

fn map_reqwest_error(err: reqwest::Error) -> TransportError {
    if err.is_timeout() {
        TransportError::Timeout(err.to_string())
    } else if err.is_connect() {
        TransportError::Connect(err.to_string())
    } else {
        TransportError::Request(err.to_string())
    }
}

#[must_use]
pub fn resolve_emulation(impersonate: &str) -> Profile {
    let norm = impersonate
        .trim()
        .to_ascii_lowercase()
        .replace(['-', '_'], "");
    match norm.as_str() {
        "" | "chrome" | "chrome136" => Emulation::Chrome136,
        "chrome131" => Emulation::Chrome131,
        "chrome132" => Emulation::Chrome132,
        "chrome133" => Emulation::Chrome133,
        "chrome134" => Emulation::Chrome134,
        "chrome135" => Emulation::Chrome135,
        "chrome137" => Emulation::Chrome137,
        "chrome138" => Emulation::Chrome138,
        "chrome139" => Emulation::Chrome139,
        "chrome140" => Emulation::Chrome140,
        "chrome141" => Emulation::Chrome141,
        "chrome142" => Emulation::Chrome142,
        "chrome143" => Emulation::Chrome143,
        "chrome144" => Emulation::Chrome144,
        "chrome145" => Emulation::Chrome145,
        "firefox" | "firefox136" => Emulation::Firefox136,
        "firefox135" => Emulation::Firefox135,
        "safari" | "safari18" => Emulation::Safari18,
        "edge" | "edge131" => Emulation::Edge131,
        "edge136" => Emulation::Edge136,
        other => {
            tracing::debug!(
                profile = %other,
                "Unrecognized impersonate profile; defaulting to Chrome136"
            );
            Emulation::Chrome136
        }
    }
}

fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("set-cookie")
        || name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("x-api-key")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_debug_redacts_cookies_and_auth() {
        let mut req = TransportRequest::get("https://learning.oreilly.com/api/v2/search/");
        req.headers
            .push(("Cookie".into(), "orm-jwt=supersecret; _abck=ak123".into()));
        req.headers
            .push(("Authorization".into(), "Bearer my-secret-token".into()));
        req.headers
            .push(("Accept".into(), "application/json".into()));

        let dbg = format!("{req:?}");
        assert!(!dbg.contains("supersecret"));
        assert!(!dbg.contains("my-secret-token"));
        assert!(dbg.contains("[REDACTED]"));
        assert!(dbg.contains("application/json"));

        let resp = TransportResponse {
            status: 200,
            url: "https://learning.oreilly.com/profile/".into(),
            headers: vec![
                ("Set-Cookie".into(), "orm-jwt=fresh-secret; Path=/".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: Bytes::from_static(b"{\"ok\":true}"),
        };
        let resp_dbg = format!("{resp:?}");
        assert!(!resp_dbg.contains("fresh-secret"));
        assert!(resp_dbg.contains("[REDACTED]"));
        assert!(resp_dbg.contains("application/json"));
    }

    #[test]
    fn wreq_transport_constructs_for_chrome_profiles() {
        assert_eq!(resolve_emulation("chrome"), Profile::Chrome136);
        assert_eq!(resolve_emulation("Chrome131"), Profile::Chrome131);
        assert!(WreqTransport::new("chrome", Duration::from_secs(10)).is_ok());
        assert!(WreqTransport::new("chrome131", Duration::from_secs(10)).is_ok());
    }
}
