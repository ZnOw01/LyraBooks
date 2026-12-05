use axum::{Router, routing::get};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use lyrabooks_api::{
    AuthService, BookService, HttpMethod, OreillyClient, OreillyHttpClient, TransportRequest,
    UpstreamTransport, WreqTransport,
};
use lyrabooks_core::{BookMetadata, ErrorCode, LyraBooksConfig, SearchScope, SessionStore};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn make_test_config(tmp: &TempDir, base_url: &str) -> LyraBooksConfig {
    let mut env = HashMap::new();
    env.insert("ENVIRONMENT".to_owned(), "test".to_owned());
    env.insert("BASE_URL".to_owned(), base_url.to_owned());
    env.insert("IMPERSONATE".to_owned(), String::new());
    env.insert("REQUEST_DELAY".to_owned(), "0".to_owned());
    env.insert("REQUEST_RETRIES".to_owned(), "2".to_owned());
    env.insert("REQUEST_RETRY_BACKOFF".to_owned(), "0.01".to_owned());
    env.insert(
        "DATA_DIR".to_owned(),
        tmp.path().join("data").display().to_string(),
    );
    env.insert(
        "OUTPUT_DIR".to_owned(),
        tmp.path().join("output").display().to_string(),
    );
    let config_dir = tmp.path().join("config");
    LyraBooksConfig::from_sources(&env, &HashMap::new(), tmp.path(), &config_dir).unwrap()
}

fn open_test_store(cfg: &LyraBooksConfig) -> Arc<SessionStore> {
    Arc::new(
        SessionStore::open(
            &cfg.paths.session_db_file,
            &cfg.paths.cookies_file,
            &cfg.session,
        )
        .unwrap(),
    )
}

fn make_test_client(cfg: &LyraBooksConfig, store: Arc<SessionStore>) -> Arc<OreillyHttpClient> {
    let url = url::Url::parse(&cfg.server.base_url).unwrap();
    let host = url.host_str().unwrap().to_owned();
    Arc::new(
        OreillyHttpClient::builder(cfg, store)
            .allow_loopback_for_tests(true)
            .allowed_hosts([host, "oreilly.com".to_owned()])
            .build()
            .unwrap(),
    )
}

fn make_jwt(exp: i64) -> String {
    let h = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
    let p = URL_SAFE_NO_PAD.encode(format!(r#"{{"sub":"test-user","exp":{exp}}}"#));
    format!("{h}.{p}.sig")
}

#[tokio::test]
async fn search_filters_non_books_and_falls_back_to_epub_by_isbn() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, &server.uri());
    let store = open_test_store(&cfg);
    store
        .save_payload(&format!(
            r#"{{"orm-jwt":"{}"}}"#,
            make_jwt(Utc::now().timestamp() + 3600)
        ))
        .unwrap();
    let api = OreillyClient::from_http(make_test_client(&cfg, store));

    Mock::given(method("GET"))
        .and(path("/api/v2/search/"))
        .and(query_param("query", "rust"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {
                    "archive_id": "9781718501850",
                    "title": "Rust for Rustaceans",
                    "authors": ["Jon Gjengset"],
                    "publishers": ["No Starch Press"],
                    "content_format": "book"
                },
                {
                    "id": "vid-1",
                    "title": "Rust Video Course",
                    "authors": ["Video Author"],
                    "content_format": "video"
                }
            ]
        })))
        .mount(&server)
        .await;

    let all_books = api
        .books
        .search("rust", 10, SearchScope::All)
        .await
        .unwrap();
    assert_eq!(all_books.len(), 1);
    assert_eq!(all_books[0].id, "9781718501850");

    Mock::given(method("GET"))
        .and(path("/api/v2/search/"))
        .and(query_param("query", "nostarch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {
                    "archive_id": "9781718501850",
                    "title": "Rust for Rustaceans",
                    "authors": ["Jon Gjengset"],
                    "publishers": ["NoStarch Press"],
                    "content_format": "book"
                },
                {
                    "archive_id": "9781098150624",
                    "title": "Nostarch Guide",
                    "authors": ["Other Author"],
                    "publishers": ["Example Media"],
                    "content_format": "book"
                }
            ]
        })))
        .mount(&server)
        .await;

    let by_publisher = api
        .books
        .search("nostarch", 10, SearchScope::Publisher)
        .await
        .unwrap();
    assert_eq!(by_publisher.len(), 1);
    assert_eq!(by_publisher[0].id, "9781718501850");

    Mock::given(method("GET"))
        .and(path("/api/v2/search/"))
        .and(query_param("query", "9781098150624"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": []
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/epubs/urn:orm:book:9781098150624/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "title": "Fallback Book",
            "authors": ["Fallback Author"],
            "publishers": ["Example Press"]
        })))
        .mount(&server)
        .await;

    let fallback = api
        .books
        .search("9781098150624", 10, SearchScope::All)
        .await
        .unwrap();
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].title, "Fallback Book");
    assert_eq!(fallback[0].id, "9781098150624");

    // Query > 200 chars rejected
    let long_q = "a".repeat(201);
    let err = api
        .books
        .search(&long_q, 10, SearchScope::All)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);
}

#[tokio::test]
async fn metadata_scrapes_html_fallback_and_upgrades_cover_to_1200w() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, &server.uri());
    let store = open_test_store(&cfg);
    store
        .save_payload(&format!(
            r#"{{"orm-jwt":"{}"}}"#,
            make_jwt(Utc::now().timestamp() + 3600)
        ))
        .unwrap();
    let api = OreillyClient::from_http(make_test_client(&cfg, store));

    Mock::given(method("GET"))
        .and(path("/api/v2/epubs/urn:orm:book:9781098150624/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ourn": "urn:orm:book:9781098150624",
            "title": "Sparse Metadata Book",
            "descriptions": { "text/html": "<p>Great book</p>" },
            "isbn": "9781098150624",
            "language": "en",
            "virtual_pages": 420
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/search/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{}]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/api/v2/epubs/urn:orm:book:9781098150624/files/titlepage01.html",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<html><body><p class="author">Jane Doe y John Roe</p></body></html>"#,
        ))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/api/v2/epubs/urn:orm:book:9781098150624/files/copyright-page01.html",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<html><body><span class="publishername">Test Publishing</span></body></html>"#,
        ))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/api/v2/epubs/urn:orm:book:9781098150624/files/cover.html",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<html><body><img src="/library/cover/9781098150624/250w/"/></body></html>"#,
        ))
        .mount(&server)
        .await;

    let meta = api.books.get_metadata("9781098150624").await.unwrap();
    assert_eq!(meta.title, "Sparse Metadata Book");
    assert_eq!(meta.authors, vec!["Jane Doe", "John Roe"]);
    assert_eq!(meta.publishers, vec!["Test Publishing"]);
    assert_eq!(
        meta.cover_url.as_deref(),
        Some(format!("{}/library/cover/9781098150624/1200w/", server.uri()).as_str())
    );
}

#[tokio::test]
async fn chapters_pagination_cycle_guard_and_toc_reordering() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, &server.uri());
    let store = open_test_store(&cfg);
    let api = OreillyClient::from_http(make_test_client(&cfg, store));

    let page1_url = format!(
        "{}/api/v2/epub-chapters/?epub_identifier=urn:orm:book:9781098150624",
        server.uri()
    );
    let page2_url = format!("{}/api/v2/epub-chapters/?page=2", server.uri());

    Mock::given(method("GET"))
        .and(path("/api/v2/epub-chapters/"))
        .and(query_param("epub_identifier", "urn:orm:book:9781098150624"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {
                    "ourn": "urn:orm:ch:back",
                    "title": "Index",
                    "reference_id": "9781098150624-/ix01.xhtml",
                    "content_url": format!("{}/files/ix01.xhtml", server.uri())
                },
                {
                    "ourn": "urn:orm:ch:2",
                    "title": "Chapter 2",
                    "reference_id": "9781098150624-/ch02.xhtml",
                    "content_url": format!("{}/files/ch02.xhtml", server.uri())
                }
            ],
            "next": page2_url
        })))
        .mount(&server)
        .await;

    // Page 2 intentionally points back to page 1 to test cycle guard!
    Mock::given(method("GET"))
        .and(path("/api/v2/epub-chapters/"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {
                    "ourn": "urn:orm:ch:cover",
                    "title": "Cover",
                    "reference_id": "9781098150624-/cover.xhtml",
                    "content_url": format!("{}/files/cover.xhtml", server.uri())
                },
                {
                    "ourn": "urn:orm:ch:1",
                    "title": "Chapter 1",
                    "reference_id": "9781098150624-/ch01.xhtml",
                    "content_url": format!("{}/files/ch01.xhtml", server.uri())
                }
            ],
            "next": page1_url
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/api/v2/epubs/urn:orm:book:9781098150624/table-of-contents/",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {
                    "reference_id": "9781098150624-/ch01.xhtml",
                    "title": "Chapter 1",
                    "children": []
                },
                {
                    "reference_id": "9781098150624-/ch02.xhtml",
                    "title": "Chapter 2",
                    "children": []
                }
            ]
        })))
        .mount(&server)
        .await;

    let chapters = api
        .chapters
        .fetch_chapters("9781098150624", None::<&BookMetadata>)
        .await
        .unwrap();
    let filenames: Vec<&str> = chapters.iter().map(|c| c.filename.as_str()).collect();
    assert_eq!(
        filenames,
        vec!["cover.xhtml", "ch01.xhtml", "ch02.xhtml", "ix01.xhtml"]
    );
}

#[tokio::test]
async fn assets_magic_bytes_css_urls_broken_image_skip_and_cancel() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, &server.uri());
    let store = open_test_store(&cfg);
    store
        .save_payload(&format!(
            r#"{{"orm-jwt":"{}"}}"#,
            make_jwt(Utc::now().timestamp() + 3600)
        ))
        .unwrap();
    let api = OreillyClient::from_http(make_test_client(&cfg, store));

    // Image served with .bin URL but PNG magic bytes
    Mock::given(method("GET"))
        .and(path("/img/diagram.bin"))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(b"\x89PNG\r\n\x1a\npngbytes".to_vec()),
        )
        .mount(&server)
        .await;

    // Broken 404 image should be skipped with warning
    Mock::given(method("GET"))
        .and(path("/img/missing.png"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    // CSS with safe relative asset + traversal/data/external refs
    let css_body = r#"
        body { background: url("images/bg.jpg"); }
        .bad1 { background: url("../../secret.png"); }
        .bad2 { background: url("data:image/png;base64,AAA"); }
        .bad3 { background: url("https://evil.com/x.png"); }
        .bad4 { background: url("/etc/passwd"); }
    "#;
    Mock::given(method("GET"))
        .and(path("/styles/main.css"))
        .respond_with(ResponseTemplate::new(200).set_body_string(css_body))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/styles/images/bg.jpg"))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(b"\xff\xd8\xff\xe0jpegdata".to_vec()),
        )
        .mount(&server)
        .await;

    let oebps = tmp.path().join("OEBPS");
    let img_urls = vec![
        format!("{}/img/diagram.bin", server.uri()),
        format!("{}/img/missing.png", server.uri()),
    ];
    let img_map = api
        .assets
        .download_all_images(&img_urls, &oebps, None, None)
        .await
        .unwrap();
    assert_eq!(img_map.len(), 1);
    let saved_png = img_map.get(&img_urls[0]).unwrap();
    assert_eq!(saved_png.extension().and_then(|e| e.to_str()), Some("png"));
    assert!(saved_png.exists());

    let css_urls = vec![format!("{}/styles/main.css", server.uri())];
    api.assets
        .download_all_css(&css_urls, &oebps, None, None)
        .await
        .unwrap();
    assert!(oebps.join("Styles/Style00.css").is_file());

    api.assets
        .download_css_assets(&css_urls, &oebps, None)
        .await
        .unwrap();
    assert!(oebps.join("Styles/images/bg.jpg").is_file());
    assert!(!tmp.path().join("secret.png").exists());

    // Cooperative cancellation aborts immediately
    let cancelled = AtomicBool::new(true);
    let cancel_err = api
        .assets
        .download_chapter(
            &format!("{}/styles/main.css", server.uri()),
            Some(&|| cancelled.load(Ordering::Relaxed)),
        )
        .await
        .unwrap_err();
    assert_eq!(cancel_err.code, ErrorCode::DownloadCancelled);

    // UpstreamBlocked inside download_all_images MUST abort immediately instead of skipping
    Mock::given(method("GET"))
        .and(path("/img/blocked.png"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_raw("<html><title>Access Denied</title></html>", "text/html"),
        )
        .mount(&server)
        .await;
    let blocked_err = api
        .assets
        .download_all_images(
            &[format!("{}/img/blocked.png", server.uri())],
            &oebps,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(blocked_err.code, ErrorCode::UpstreamBlocked);
}

#[tokio::test]
async fn akamai_403_classification_no_retry_and_set_cookie_guard() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, &server.uri());
    let store = open_test_store(&cfg);

    // 1. Empty store + Set-Cookie: _abck -> must NOT persist Akamai-only cookies; 403 -> AuthRequired
    Mock::given(method("GET"))
        .and(path("/api/v2/search/"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_raw("<html>Access Denied</html>", "text/html")
                .insert_header("set-cookie", "_abck=akamai-only-123; Path=/"),
        )
        .mount(&server)
        .await;

    let client = make_test_client(&cfg, Arc::clone(&store));
    let books = BookService::new(Arc::clone(&client));
    let err1 = books.search("rust", 5, SearchScope::All).await.unwrap_err();
    assert_eq!(err1.code, ErrorCode::AuthRequired);
    assert!(!store.has_session_cookies().unwrap());
    assert!(store.get_cookie_records().unwrap().is_empty());

    // 2. With orm-jwt present + HTML "Access Denied" 403 -> UpstreamBlocked, NEVER retried (hits == 1)
    let hit_counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = Arc::clone(&hit_counter);
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/search/"))
        .respond_with(move |_req: &Request| {
            counter_clone.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(403)
                .set_body_raw(
                    "<html><body><h1>Access Denied</h1></body></html>",
                    "text/html; charset=utf-8",
                )
                .insert_header("set-cookie", "_abck=refreshed-bot-cookie; Path=/")
        })
        .mount(&server2)
        .await;

    let cfg2 = make_test_config(&tmp, &server2.uri());
    store
        .save_payload(&format!(
            r#"{{"orm-jwt":"{}"}}"#,
            make_jwt(Utc::now().timestamp() + 3600)
        ))
        .unwrap();
    let client2 = make_test_client(&cfg2, Arc::clone(&store));
    let books2 = BookService::new(Arc::clone(&client2));
    let err2 = books2
        .search("rust", 5, SearchScope::All)
        .await
        .unwrap_err();
    assert_eq!(err2.code, ErrorCode::UpstreamBlocked);
    assert_eq!(hit_counter.load(Ordering::SeqCst), 1);

    // Since orm-jwt exists in store, Set-Cookie: _abck WAS persisted
    let cookies = store.get_cookies_map().unwrap();
    assert_eq!(
        cookies.get("_abck").map(String::as_str),
        Some("refreshed-bot-cookie")
    );

    // 3. With orm-jwt present + JSON 403 -> SessionRejected
    let server3 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/search/"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_raw(r#"{"detail":"Invalid token"}"#, "application/json"),
        )
        .mount(&server3)
        .await;

    let cfg3 = make_test_config(&tmp, &server3.uri());
    let client3 = make_test_client(&cfg3, Arc::clone(&store));
    let books3 = BookService::new(Arc::clone(&client3));
    let err3 = books3
        .search("rust", 5, SearchScope::All)
        .await
        .unwrap_err();
    assert_eq!(err3.code, ErrorCode::SessionRejected);
}

#[tokio::test]
async fn ssrf_production_blocks_loopback_and_redirect_loop_and_oversized_body() {
    let tmp = TempDir::new().unwrap();
    // Production config (allow_loopback_for_tests defaults to false)
    let mut prod_cfg = make_test_config(&tmp, "https://learning.oreilly.com");
    prod_cfg.http.max_response_size_mb = 1; // 1 MiB
    let store = open_test_store(&prod_cfg);
    let prod_client = OreillyHttpClient::new(&prod_cfg, Arc::clone(&store)).unwrap();

    assert!(
        prod_client
            .get("http://127.0.0.1:8080/api", false)
            .await
            .is_err()
    );
    assert!(
        prod_client
            .get("https://localhost/profile/", false)
            .await
            .is_err()
    );
    assert!(
        prod_client
            .get("https://evil.com/steal", false)
            .await
            .is_err()
    );
    assert!(
        prod_client
            .get("https://user:pass@learning.oreilly.com/", false)
            .await
            .is_err()
    );

    // Test server with unsafe redirect, redirect loop, and oversized body
    let server = MockServer::start().await;
    let mut test_cfg = make_test_config(&tmp, &server.uri());
    test_cfg.http.max_response_size_mb = 1;
    let test_client = make_test_client(&test_cfg, Arc::clone(&store));

    Mock::given(method("GET"))
        .and(path("/unsafe-redirect"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "https://evil.com/steal"),
        )
        .mount(&server)
        .await;
    let redir_err = test_client.get("/unsafe-redirect", true).await.unwrap_err();
    assert!(redir_err.message.contains("Blocked unsafe redirect URL"));

    Mock::given(method("GET"))
        .and(path("/loop-a"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/loop-b"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/loop-b"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/loop-a"))
        .mount(&server)
        .await;
    let loop_err = test_client.get("/loop-a", true).await.unwrap_err();
    assert!(loop_err.message.contains("Redirect loop"));

    // Oversized body (> 1 MiB)
    let big_body = vec![b'x'; 1024 * 1024 + 64];
    Mock::given(method("GET"))
        .and(path("/huge"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(big_body))
        .mount(&server)
        .await;
    let size_err = test_client.get("/huge", false).await.unwrap_err();
    assert!(size_err.message.contains("exceeds configured size limit"));

    // Redirect hop limit (> 5 hops)
    for hop in 0..=6 {
        Mock::given(method("GET"))
            .and(path(format!("/hop/{hop}")))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", format!("/hop/{}", hop + 1)),
            )
            .mount(&server)
            .await;
    }
    let hop_err = test_client.get("/hop/0", true).await.unwrap_err();
    assert!(hop_err.message.contains("Redirect limit exceeded"));
}

#[tokio::test]
async fn jwt_precheck_and_cookie_save_rollback_on_invalid_session() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, &server.uri());
    let store = open_test_store(&cfg);

    let now = Utc::now().timestamp();
    let expired_jwt = make_jwt(now - 100);
    let valid_jwt = make_jwt(now + 3600);

    // 1. Expired JWT without orm-rt returns not_authenticated without probing /profile/
    store
        .save_payload(&format!(r#"{{"orm-jwt":"{expired_jwt}"}}"#))
        .unwrap();
    let client = make_test_client(&cfg, Arc::clone(&store));
    let auth = AuthService::new(Arc::clone(&client));
    let status = auth.get_status().await.unwrap();
    assert!(!status.valid);
    assert_eq!(status.reason.as_deref(), Some("not_authenticated"));

    // 2. Establish a valid initial session ("old-valid")
    let old_payload = format!(r#"{{"orm-jwt":"{valid_jwt}","orm-rt":"old-rt"}}"#);
    store.save_payload(&old_payload).unwrap();
    client.reload_cookies().unwrap();

    // Mock /profile/ so "bad-jwt" returns Expired subscription, while "valid-jwt" returns Enterprise
    Mock::given(method("GET"))
        .and(path("/profile/"))
        .and(header(
            "cookie",
            format!("orm-jwt={valid_jwt}; orm-rt=new-rt").as_str(),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"user_type": "Expired"})),
        )
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/profile/"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"user_type": "Enterprise"})),
        )
        .mount(&server)
        .await;

    // Attempt to save cookies with new-rt that probe as Expired -> MUST fail and roll back to old-rt
    let failing_payload = format!(r#"{{"orm-jwt":"{valid_jwt}","orm-rt":"new-rt"}}"#);
    let save_err = auth
        .save_and_verify_cookies(&failing_payload)
        .await
        .unwrap_err();
    assert_eq!(save_err.code, ErrorCode::InvalidSessionAfterCookies);

    let restored = store.get_cookies_map().unwrap();
    assert_eq!(restored.get("orm-rt").map(String::as_str), Some("old-rt"));
    assert_eq!(client.cookie_value("orm-rt").as_deref(), Some("old-rt"));
}

#[tokio::test]
async fn wreq_transport_drops_competing_user_agent_and_hits_local_axum() {
    let seen_ua = Arc::new(Mutex::new(None::<String>));
    let seen_ua_clone = Arc::clone(&seen_ua);

    let app = Router::new().route(
        "/echo",
        get(move |headers: axum::http::HeaderMap| {
            let ua = headers
                .get(axum::http::header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            *seen_ua_clone.lock() = ua;
            async { "ok" }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let transport = WreqTransport::new("chrome131", Duration::from_secs(10)).unwrap();
    let mut req = TransportRequest::get(format!("http://{addr}/echo"));
    req.method = HttpMethod::Get;
    req.headers
        .push(("User-Agent".into(), "competing-custom-ua/1.0".into()));

    let resp = transport.request(req).await.unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "ok");

    let recorded_ua = seen_ua.lock().clone().unwrap_or_default();
    assert!(!recorded_ua.contains("competing-custom-ua"));
    assert!(recorded_ua.contains("Chrome/"));
}

#[tokio::test]
async fn rate_limiter_spaces_concurrent_requests_and_retries_transport_errors() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let mut cfg = make_test_config(&tmp, &server.uri());
    cfg.http.delay = 0.08;
    let store = open_test_store(&cfg);
    let client = make_test_client(&cfg, store);

    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(200).set_body_string("pong"))
        .mount(&server)
        .await;

    let start = Instant::now();
    let (r1, r2, r3) = tokio::join!(
        client.get("/ping", false),
        client.get("/ping", false),
        client.get("/ping", false),
    );
    assert_eq!(r1.unwrap().status, 200);
    assert_eq!(r2.unwrap().status, 200);
    assert_eq!(r3.unwrap().status, 200);
    assert!(start.elapsed() >= Duration::from_millis(140));

    // Transport error retry check using a mock transport that fails twice then succeeds
    struct FlakyTransport {
        attempts: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl UpstreamTransport for FlakyTransport {
        async fn request(
            &self,
            req: TransportRequest,
        ) -> Result<lyrabooks_api::TransportResponse, lyrabooks_api::TransportError> {
            let n = self.attempts.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                return Err(lyrabooks_api::TransportError::Connect(
                    "transient reset".into(),
                ));
            }
            Ok(lyrabooks_api::TransportResponse {
                status: 200,
                url: req.url,
                headers: vec![],
                body: bytes::Bytes::from_static(b"recovered"),
            })
        }
    }

    let flaky = Arc::new(FlakyTransport {
        attempts: AtomicUsize::new(0),
    });
    let mut retry_cfg = make_test_config(&tmp, "https://learning.oreilly.com");
    retry_cfg.http.delay = 0.0;
    retry_cfg.http.retries = 2;
    retry_cfg.http.retry_backoff = 0.005;
    let store2 = open_test_store(&retry_cfg);
    let retry_client = OreillyHttpClient::builder(&retry_cfg, store2)
        .transport(flaky.clone())
        .resolve_dns(false)
        .build()
        .unwrap();

    let res = retry_client.get_text("/ok", false).await.unwrap();
    assert_eq!(res, "recovered");
    assert_eq!(flaky.attempts.load(Ordering::SeqCst), 3);
}
