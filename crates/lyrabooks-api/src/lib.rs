//! O'Reilly V2 API client, SSRF/redirect validation, rate limiter,
//! Akamai 403 classification, and wreq browser TLS/HTTP2 transport.

pub mod assets;
pub mod auth;
pub mod book;
pub mod chapters;
pub mod http_client;
pub mod transport;

pub use assets::{
    AssetProgress, AssetsService, CancelCheck, detect_image_ext, extract_safe_css_urls,
    filename_from_url,
};
pub use auth::{AuthService, evaluate_jwt_token, parse_profile_response};
pub use book::{BookService, MAX_SEARCH_QUERY_CHARS, book_urn, upgrade_cover_url};
pub use chapters::{ChaptersService, extract_filename};
pub use http_client::{
    OreillyHttpClient, OreillyHttpClientBuilder, default_allowed_hosts, parse_set_cookie_header,
};
pub use transport::{
    HttpMethod, ReqwestTransport, TransportError, TransportRequest, TransportResponse,
    UpstreamTransport, WreqTransport, resolve_emulation,
};

use lyrabooks_core::{LyraBooksConfig, LyraBooksResult, SessionStore};
use std::sync::Arc;

/// Unified O'Reilly API facade bundling the shared HTTP client and domain services.
#[derive(Debug, Clone)]
pub struct OreillyClient {
    pub http: Arc<OreillyHttpClient>,
    pub auth: AuthService,
    pub books: BookService,
    pub chapters: ChaptersService,
    pub assets: AssetsService,
}

impl OreillyClient {
    /// Construct a production [`OreillyClient`] using `config` and `session_store`.
    pub fn new(
        config: &LyraBooksConfig,
        session_store: Arc<SessionStore>,
    ) -> LyraBooksResult<Self> {
        let http = Arc::new(OreillyHttpClient::new(config, session_store)?);
        Ok(Self::from_http(http))
    }

    /// Construct an [`OreillyClient`] from an already-built [`OreillyHttpClient`]
    /// (for example, built via [`OreillyHttpClient::builder`] in integration tests).
    #[must_use]
    pub fn from_http(http: Arc<OreillyHttpClient>) -> Self {
        Self {
            auth: AuthService::new(Arc::clone(&http)),
            books: BookService::new(Arc::clone(&http)),
            chapters: ChaptersService::new(Arc::clone(&http)),
            assets: AssetsService::new(Arc::clone(&http)),
            http,
        }
    }
}

/// Backward-compatible dependency smoke check retained for unported downstream crates.
#[doc(hidden)]
pub fn smoke_api_deps() {}
