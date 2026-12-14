use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use lyrabooks_api::{OreillyClient, OreillyHttpClient};
use lyrabooks_core::{
    CancelOutcome, DownloadFormat, ErrorCode, JobStatus, LyraBooksConfig, OutputGuard,
    STAGING_DIRNAME, SessionStore,
};
use lyrabooks_export::pdf_page_count;
use lyrabooks_queue::{DownloadQueueService, QueueEvent};
use std::collections::HashMap;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Notify;

const BOOK_ID: &str = "9781098150624";
// Synthetic 3-part JWT with exp=4102444800 (2100-01-01) so JWT pre-check passes.
const SECRET_COOKIE_TOKEN: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJzeW50aGV0aWMiLCJleHAiOjQxMDI0NDQ4MDB9.synthetic_secret_jwt_payload_do_not_leak";

/// Valid 1x1 RGB PNG image bytes for fixture responses.
const TEST_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92, 0xef, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

#[derive(Clone, Default)]
struct MockGate {
    gate_chapters: bool,
    gate_open: Arc<AtomicBool>,
    chapter_entered: Arc<Notify>,
    release_notify: Arc<Notify>,
    fail_metadata: bool,
}

#[derive(Clone)]
struct MockServerState {
    base_url: String,
    gate: MockGate,
}

async fn spawn_fixture_server(gate: MockGate) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let state = MockServerState {
        base_url: base_url.clone(),
        gate,
    };

    let app = Router::new()
        .route(
            "/api/v2/epubs/urn:orm:book:9781098150624/",
            get(handle_metadata),
        )
        .route("/api/v2/search/", get(handle_search))
        .route("/api/v2/epub-chapters/", get(handle_chapters))
        .route(
            "/api/v2/epubs/urn:orm:book:9781098150624/table-of-contents/",
            get(handle_toc),
        )
        .route("/library/cover/9781098150624/1200w/", get(handle_png))
        .route("/files/ch01.html", get(handle_ch01))
        .route("/files/ch02.html", get(handle_ch02))
        .route("/styles/main.css", get(handle_css))
        .route("/styles/bg.png", get(handle_png))
        .route("/styles/icon.png", get(handle_png))
        .route("/images/fig1.png", get(handle_png))
        .with_state(state);

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (base_url, handle)
}

async fn handle_metadata(State(state): State<MockServerState>) -> impl IntoResponse {
    if state.gate.fail_metadata {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::json!({ "detail": "synthetic upstream error" }).to_string(),
        );
    }

    let body = serde_json::json!({
        "id": BOOK_ID,
        "ourn": format!("urn:orm:book:{BOOK_ID}"),
        "title": "Fixture Rust Queue Book",
        "authors": ["Ada Example", "Alan Fixture"],
        "publishers": ["Sample Technical Press"],
        "descriptions": { "text/html": "<p>Synthetic fixture book for queue integration tests.</p>" },
        "cover_url": format!("{}/library/cover/{BOOK_ID}/1200w/", state.base_url),
        "isbn": BOOK_ID,
        "language": "en",
        "publication_date": "2025-02-01",
        "virtual_pages": 42,
        "chapters": format!("{}/api/v2/epub-chapters/?epub_identifier=urn:orm:book:{BOOK_ID}", state.base_url),
        "table_of_contents": format!("{}/api/v2/epubs/urn:orm:book:{BOOK_ID}/table-of-contents/", state.base_url),
    })
    .to_string();

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
}

async fn handle_search() -> impl IntoResponse {
    let body = serde_json::json!({
        "results": [{
            "archive_id": BOOK_ID,
            "title": "Fixture Rust Queue Book",
            "authors": ["Ada Example", "Alan Fixture"],
            "publishers": ["Sample Technical Press"],
            "content_format": "book"
        }]
    })
    .to_string();
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
}

async fn handle_chapters(State(state): State<MockServerState>) -> impl IntoResponse {
    // Deliberately return ch02 before ch01 so TOC reordering is exercised!
    let body = serde_json::json!({
        "next": null,
        "results": [
            {
                "ourn": "urn:orm:chapter:ch02",
                "title": "Chapter 2: Persistence",
                "reference_id": format!("{BOOK_ID}-/ch02.html"),
                "content_url": format!("{}/files/ch02.html", state.base_url),
                "related_assets": {
                    "images": [],
                    "stylesheets": [format!("{}/styles/main.css", state.base_url)]
                },
                "virtual_pages": 20,
                "minutes_required": 12.0
            },
            {
                "ourn": "urn:orm:chapter:ch01",
                "title": "Chapter 1: Foundations",
                "reference_id": format!("{BOOK_ID}-/ch01.html"),
                "content_url": format!("{}/files/ch01.html", state.base_url),
                "related_assets": {
                    "images": [format!("{}/images/fig1.png", state.base_url)],
                    "stylesheets": [format!("{}/styles/main.css", state.base_url)]
                },
                "virtual_pages": 22,
                "minutes_required": 15.0
            }
        ]
    })
    .to_string();

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
}

async fn handle_toc() -> impl IntoResponse {
    let body = serde_json::json!([
        {
            "reference_id": format!("{BOOK_ID}-/ch01.html"),
            "title": "Chapter 1: Foundations",
            "href": "ch01.html",
            "children": []
        },
        {
            "reference_id": format!("{BOOK_ID}-/ch02.html"),
            "title": "Chapter 2: Persistence",
            "href": "ch02.html",
            "children": []
        }
    ])
    .to_string();

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
}

async fn handle_ch01(State(state): State<MockServerState>) -> impl IntoResponse {
    if state.gate.gate_chapters && !state.gate.gate_open.load(Ordering::Acquire) {
        state.gate.chapter_entered.notify_waiters();
        while !state.gate.gate_open.load(Ordering::Acquire) {
            let notified = state.gate.release_notify.notified();
            if state.gate.gate_open.load(Ordering::Acquire) {
                break;
            }
            notified.await;
        }
    }

    let html = format!(
        r#"<html><body><div id="sbo-rt-content">
        <h1>Chapter 1: Foundations</h1>
        <p class="callout-note">First chapter text with AT&amp;T and raw &amp; entity.</p>
        <p><a href="ch02.html#sec2">Jump to Chapter 2</a></p>
        <img src="{}/images/fig1.png" alt="Figure 1" />
        </div></body></html>"#,
        state.base_url
    );
    (StatusCode::OK, [(header::CONTENT_TYPE, "text/html")], html)
}

async fn handle_ch02() -> impl IntoResponse {
    let html = r#"<html><body><div id="sbo-rt-content">
        <h1 id="sec2">Chapter 2: Persistence</h1>
        <p>Second chapter content verified.</p>
        </div></body></html>"#;
    (StatusCode::OK, [(header::CONTENT_TYPE, "text/html")], html)
}

async fn handle_css() -> impl IntoResponse {
    let css = r#"
        body { background-image: url("bg.png"); }
        .callout-note::before { content: url("icon.png"); }
    "#;
    (StatusCode::OK, [(header::CONTENT_TYPE, "text/css")], css)
}

async fn handle_png() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "image/png")],
        TEST_PNG,
    )
}

fn make_test_config(tmp: &TempDir, base_url: &str, max_queued_jobs: usize) -> LyraBooksConfig {
    let mut env = HashMap::new();
    env.insert("ENVIRONMENT".to_owned(), "test".to_owned());
    env.insert("BASE_URL".to_owned(), base_url.to_owned());
    env.insert("IMPERSONATE".to_owned(), String::new());
    env.insert("REQUEST_DELAY".to_owned(), "0".to_owned());
    env.insert("REQUEST_RETRIES".to_owned(), "0".to_owned());
    env.insert("REQUEST_TIMEOUT".to_owned(), "10".to_owned());
    env.insert("REQUEST_TIMEOUT_SECONDS".to_owned(), "60".to_owned());
    env.insert(
        "LYRABOOKS_QUEUE__POLL_INTERVAL_SECONDS".to_owned(),
        "0.05".to_owned(),
    );
    env.insert(
        "LYRABOOKS_QUEUE__MAX_QUEUED_JOBS".to_owned(),
        max_queued_jobs.to_string(),
    );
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

fn build_test_service(cfg: &LyraBooksConfig) -> (DownloadQueueService, Arc<OutputGuard>) {
    let store = Arc::new(
        SessionStore::open(
            &cfg.paths.session_db_file,
            &cfg.paths.cookies_file,
            &cfg.session,
        )
        .unwrap(),
    );
    store
        .save_payload(&format!(r#"{{"orm-jwt":"{SECRET_COOKIE_TOKEN}"}}"#))
        .unwrap();

    let host = "127.0.0.1".to_owned();
    let http = Arc::new(
        OreillyHttpClient::builder(cfg, store)
            .allow_loopback_for_tests(true)
            .allowed_hosts([host, "oreilly.com".to_owned()])
            .build()
            .unwrap(),
    );
    let client = Arc::new(OreillyClient::from_http(http));
    let output_guard = Arc::new(OutputGuard::new(&cfg.paths.output_root).unwrap());
    let queue =
        DownloadQueueService::start(cfg.clone(), client, Arc::clone(&output_guard), None).unwrap();
    (queue, output_guard)
}

/// Extract entry names from a ZIP archive central directory (`PK\x01\x02`).
fn zip_entry_names(bytes: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut i = 0usize;
    while i + 46 <= bytes.len() {
        if &bytes[i..i + 4] == b"PK\x01\x02" {
            let name_len = u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]) as usize;
            let extra_len = u16::from_le_bytes([bytes[i + 30], bytes[i + 31]]) as usize;
            let comment_len = u16::from_le_bytes([bytes[i + 32], bytes[i + 33]]) as usize;
            let start = i + 46;
            let end = start + name_len;
            if end <= bytes.len() {
                names.push(String::from_utf8_lossy(&bytes[start..end]).into_owned());
            }
            i = start + name_len + extra_len + comment_len;
        } else {
            i += 1;
        }
    }
    names
}

#[tokio::test]
async fn end_to_end_epub_and_pdf_pipeline_produces_valid_contained_outputs() {
    let tmp = TempDir::new().unwrap();
    let (base_url, server_handle) = spawn_fixture_server(MockGate::default()).await;
    let cfg = make_test_config(&tmp, &base_url, 10);
    let (queue, output_guard) = build_test_service(&cfg);

    let wake_hits = Arc::new(AtomicUsize::new(0));
    let wake_hits_cb = Arc::clone(&wake_hits);
    queue.set_wake_callback(Some(Arc::new(move || {
        wake_hits_cb.fetch_add(1, Ordering::Relaxed);
    })));
    let mut events = queue.subscribe_updates();

    let job = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Epub, DownloadFormat::Pdf],
            None,
            &cfg.paths.output_dir,
            false,
        )
        .unwrap();

    let completed = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match events.recv().await {
                Ok(QueueEvent::Completed(rec)) if rec.job_id == job.job_id => break rec,
                Ok(QueueEvent::Failed(rec)) if rec.job_id == job.job_id => {
                    panic!("unexpected job failure: {:?} {:?}", rec.code, rec.error);
                }
                Ok(_) => continue,
                Err(e) => panic!("event channel error: {e}"),
            }
        }
    })
    .await
    .expect("timed out waiting for completion");

    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.percentage, 100);
    assert!(wake_hits.load(Ordering::Relaxed) > 0);

    let epub_path = PathBuf::from(completed.epub.as_ref().expect("epub path"));
    assert_eq!(completed.pdf.len(), 1);
    let pdf_path = PathBuf::from(&completed.pdf[0]);

    // Verify path containment via OutputGuard
    assert!(output_guard.validate_reveal_path(&epub_path).is_ok());
    assert!(output_guard.validate_reveal_path(&pdf_path).is_ok());

    // Staging and intermediate EPUB folders must be cleaned up
    assert!(
        !cfg.paths
            .output_dir
            .join(STAGING_DIRNAME)
            .join(&job.job_id)
            .exists()
    );
    let book_dir = epub_path.parent().unwrap();
    assert!(!book_dir.join("OEBPS").exists());
    assert!(!book_dir.join("META-INF").exists());
    assert!(!book_dir.join("mimetype").exists());

    // Verify EPUB ZIP structure & stored mimetype first
    let epub_bytes = fs::read(&epub_path).unwrap();
    assert!(epub_bytes.starts_with(b"PK\x03\x04"));
    let first_method = u16::from_le_bytes([epub_bytes[8], epub_bytes[9]]);
    assert_eq!(
        first_method, 0,
        "mimetype entry must use CompressionMethod::Stored"
    );
    let first_name_len = u16::from_le_bytes([epub_bytes[26], epub_bytes[27]]) as usize;
    let first_extra_len = u16::from_le_bytes([epub_bytes[28], epub_bytes[29]]) as usize;
    assert_eq!(&epub_bytes[30..30 + first_name_len], b"mimetype");
    let payload_start = 30 + first_name_len + first_extra_len;
    assert_eq!(
        &epub_bytes[payload_start..payload_start + 20],
        b"application/epub+zip"
    );

    let entries = zip_entry_names(&epub_bytes);
    for expected in [
        "mimetype",
        "META-INF/container.xml",
        "OEBPS/content.opf",
        "OEBPS/toc.ncx",
        "OEBPS/nav.xhtml",
        "OEBPS/ch01.xhtml",
        "OEBPS/ch02.xhtml",
        "OEBPS/Styles/Style00.css",
        "OEBPS/Images/cover.png",
        "OEBPS/Images/fig1.png",
    ] {
        assert!(
            entries.iter().any(|e| e == expected),
            "missing ZIP entry {expected}; entries={entries:?}"
        );
    }

    // Verify PDF header and lopdf page count > 0
    let pdf_bytes = fs::read(&pdf_path).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF-"));
    assert!(pdf_page_count(&pdf_bytes).unwrap() > 0);

    assert!(queue.shutdown(Duration::from_secs(3)).await);
    server_handle.abort();
}

#[tokio::test]
async fn restart_recovery_requeues_inflight_job_after_graceful_shutdown() {
    let tmp = TempDir::new().unwrap();
    let gate = MockGate {
        gate_chapters: true,
        gate_open: Arc::new(AtomicBool::new(false)),
        chapter_entered: Arc::new(Notify::new()),
        release_notify: Arc::new(Notify::new()),
        fail_metadata: false,
    };
    let (base_url, server_handle) = spawn_fixture_server(gate.clone()).await;
    let cfg = make_test_config(&tmp, &base_url, 10);

    let job_id;
    {
        let (queue1, _guard) = build_test_service(&cfg);
        let job = queue1
            .enqueue_download(
                BOOK_ID,
                vec![DownloadFormat::Epub],
                None,
                &cfg.paths.output_dir,
                false,
            )
            .unwrap();
        job_id = job.job_id.clone();

        tokio::time::timeout(Duration::from_secs(5), gate.chapter_entered.notified())
            .await
            .expect("worker never reached gated chapter handler");

        assert!(queue1.shutdown(Duration::from_secs(3)).await);

        let paused_row = queue1.get_job(&job_id).unwrap().unwrap();
        assert!(
            !paused_row.status.is_terminal(),
            "expected non-terminal status after shutdown, got {:?}",
            paused_row.status
        );
        assert!(
            !paused_row.cancel_requested,
            "graceful shutdown must keep cancel_requested = 0"
        );

        let staging_job = cfg.paths.output_dir.join(STAGING_DIRNAME).join(&job_id);
        assert!(
            !staging_job.exists(),
            "staging dir should be cleaned on shutdown"
        );
    }

    // Reconstruct a new DownloadQueueService on the exact same SQLite DB while gate is still closed.
    let (queue2, _guard2) = build_test_service(&cfg);
    let mut events2 = queue2.subscribe_updates();

    // Verify requeue_inflight reset cancel_requested = 0 and kept the job resumable.
    let recovered = queue2.get_job(&job_id).unwrap().unwrap();
    assert!(!recovered.status.is_terminal());
    assert!(!recovered.cancel_requested);

    // Now ungate the server and assert the recovered job completes!
    gate.gate_open.store(true, Ordering::Release);
    gate.release_notify.notify_waiters();

    let completed = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events2.recv().await {
                Ok(QueueEvent::Completed(rec)) if rec.job_id == job_id => break rec,
                Ok(QueueEvent::Failed(rec)) if rec.job_id == job_id => {
                    panic!("recovered job failed: {:?} {:?}", rec.code, rec.error);
                }
                Ok(_) => continue,
                Err(e) => panic!("event error: {e}"),
            }
        }
    })
    .await
    .expect("recovered job did not complete");

    assert_eq!(completed.status, JobStatus::Completed);
    let epub_path = PathBuf::from(completed.epub.unwrap());
    assert!(epub_path.is_file());

    assert!(queue2.shutdown(Duration::from_secs(3)).await);
    server_handle.abort();
}

#[tokio::test]
async fn mid_download_cancel_cleans_staging_and_marks_cancelled() {
    let tmp = TempDir::new().unwrap();
    let gate = MockGate {
        gate_chapters: true,
        gate_open: Arc::new(AtomicBool::new(false)),
        chapter_entered: Arc::new(Notify::new()),
        release_notify: Arc::new(Notify::new()),
        fail_metadata: false,
    };
    let (base_url, server_handle) = spawn_fixture_server(gate.clone()).await;
    let cfg = make_test_config(&tmp, &base_url, 10);
    let (queue, _guard) = build_test_service(&cfg);
    let mut events = queue.subscribe_updates();

    let job = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Epub],
            None,
            &cfg.paths.output_dir,
            false,
        )
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), gate.chapter_entered.notified())
        .await
        .expect("worker did not reach chapter");

    let cancel_res = queue.cancel_job(&job.job_id).unwrap();
    assert_eq!(cancel_res.outcome, CancelOutcome::CancelSignalled);

    let cancelled = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(QueueEvent::Cancelled(rec)) if rec.job_id == job.job_id => break rec,
                Ok(QueueEvent::Failed(rec)) if rec.job_id == job.job_id => {
                    panic!("expected Cancelled, got Failed: {:?}", rec.error);
                }
                Ok(_) => continue,
                Err(e) => panic!("event error: {e}"),
            }
        }
    })
    .await
    .expect("did not observe Cancelled event");

    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert_eq!(cancelled.code, Some(ErrorCode::DownloadCancelled));
    assert!(cancelled.cancel_requested);

    let staging_job = cfg.paths.output_dir.join(STAGING_DIRNAME).join(&job.job_id);
    assert!(!staging_job.exists());
    // Ensure no published book folder exists
    let entries: Vec<_> = fs::read_dir(&cfg.paths.output_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name() != STAGING_DIRNAME)
        .collect();
    assert!(
        entries.is_empty(),
        "no book folder should be published on cancel"
    );

    assert!(queue.shutdown(Duration::from_secs(3)).await);
    server_handle.abort();
}

#[tokio::test]
async fn queued_cancel_queue_full_and_finalizing_too_late() {
    let tmp = TempDir::new().unwrap();
    let gate = MockGate {
        gate_chapters: true,
        gate_open: Arc::new(AtomicBool::new(false)),
        chapter_entered: Arc::new(Notify::new()),
        release_notify: Arc::new(Notify::new()),
        fail_metadata: false,
    };
    let (base_url, server_handle) = spawn_fixture_server(gate.clone()).await;
    let cfg = make_test_config(&tmp, &base_url, 1);
    let (queue, _guard) = build_test_service(&cfg);

    // Job 1 starts and blocks on the gated handler (active, not queued).
    let job1 = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Epub],
            None,
            &cfg.paths.output_dir,
            false,
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), gate.chapter_entered.notified())
        .await
        .expect("job1 did not start");

    // Job 2 occupies the single queued slot (max_queued_jobs = 1).
    let job2 = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Pdf],
            Some(vec![0]),
            &cfg.paths.output_dir,
            true,
        )
        .unwrap();
    assert_eq!(job2.status, JobStatus::Queued);

    // Job 3 exceeds max_queued_jobs -> DownloadQueueFull.
    let full_err = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Epub],
            None,
            &cfg.paths.output_dir,
            false,
        )
        .unwrap_err();
    assert_eq!(full_err.code, ErrorCode::DownloadQueueFull);

    // Cancelling queued job2 cancels immediately.
    let cancel_queued = queue.cancel_job(&job2.job_id).unwrap();
    assert_eq!(cancel_queued.outcome, CancelOutcome::CancelledImmediately);
    assert_eq!(cancel_queued.job.unwrap().status, JobStatus::Cancelled);

    // Transition active job1 into Finalizing and verify cancel returns TooLate.
    assert!(queue.repository().mark_finalizing(&job1.job_id).unwrap());
    let cancel_fin = queue.cancel_job(&job1.job_id).unwrap();
    assert_eq!(cancel_fin.outcome, CancelOutcome::TooLate);

    // Cleanly ungate and shut down.
    gate.gate_open.store(true, Ordering::Release);
    gate.release_notify.notify_waiters();
    assert!(queue.shutdown(Duration::from_secs(5)).await);
    server_handle.abort();
}

#[tokio::test]
async fn selected_chapters_validation_and_toc_order_applied() {
    let tmp = TempDir::new().unwrap();
    let (base_url, server_handle) = spawn_fixture_server(MockGate::default()).await;
    let cfg = make_test_config(&tmp, &base_url, 10);
    let (queue, _guard) = build_test_service(&cfg);
    let mut events = queue.subscribe_updates();

    // Selected chapters with EPUB must fail immediately with ChaptersNotSupportedForFormat.
    let err = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Epub],
            Some(vec![0]),
            &cfg.paths.output_dir,
            false,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ChaptersNotSupportedForFormat);

    // With PdfChapters + index [1] after TOC reorder ([ch01, ch02]), index 1 is ch02 ("Chapter 2: Persistence").
    let job = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::PdfChapters],
            Some(vec![1]),
            &cfg.paths.output_dir,
            false,
        )
        .unwrap();

    let completed = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await {
                Ok(QueueEvent::Completed(rec)) if rec.job_id == job.job_id => break rec,
                Ok(QueueEvent::Failed(rec)) if rec.job_id == job.job_id => {
                    panic!("job failed: {:?} {:?}", rec.code, rec.error);
                }
                Ok(_) => continue,
                Err(e) => panic!("event error: {e}"),
            }
        }
    })
    .await
    .expect("timed out");

    assert_eq!(completed.pdf.len(), 1);
    let chapter_pdf = PathBuf::from(&completed.pdf[0]);
    assert!(
        chapter_pdf
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("Chapter 2"),
        "expected TOC-reordered index 1 to be Chapter 2, got {}",
        chapter_pdf.display()
    );
    let bytes = fs::read(&chapter_pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    assert!(pdf_page_count(&bytes).unwrap() > 0);

    assert!(queue.shutdown(Duration::from_secs(3)).await);
    server_handle.abort();
}

#[tokio::test]
async fn flock_singleton_and_sanitized_error_trace_on_failure() {
    let tmp = TempDir::new().unwrap();
    let gate = MockGate {
        fail_metadata: true,
        ..Default::default()
    };
    let (base_url, server_handle) = spawn_fixture_server(gate).await;
    let cfg = make_test_config(&tmp, &base_url, 10);
    let (queue1, _guard) = build_test_service(&cfg);

    // Second DownloadQueueService on the same DB must fail with DownloadWorkerError (flock).
    let host = "127.0.0.1".to_owned();
    let store2 = Arc::new(
        SessionStore::open(
            &cfg.paths.session_db_file,
            &cfg.paths.cookies_file,
            &cfg.session,
        )
        .unwrap(),
    );
    let http2 = Arc::new(
        OreillyHttpClient::builder(&cfg, store2)
            .allow_loopback_for_tests(true)
            .allowed_hosts([host])
            .build()
            .unwrap(),
    );
    for _ in 0..2 {
        let job = queue1
            .enqueue_download(
                BOOK_ID,
                vec![DownloadFormat::Epub],
                None,
                &cfg.paths.output_dir,
                true,
            )
            .unwrap();
        queue1.cancel_job(&job.job_id).unwrap();
    }
    let mut second_cfg = cfg.clone();
    second_cfg.queue.terminal_job_retention = 1;
    let second_err = DownloadQueueService::start(
        second_cfg,
        Arc::new(OreillyClient::from_http(http2)),
        Arc::new(OutputGuard::new(&cfg.paths.output_root).unwrap()),
        None,
    )
    .unwrap_err();
    assert_eq!(second_err.code, ErrorCode::DownloadWorkerError);
    assert_eq!(queue1.list_recent(2).unwrap().len(), 2);

    let mut events = queue1.subscribe_updates();
    let job = queue1
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Epub],
            None,
            &cfg.paths.output_dir,
            false,
        )
        .unwrap();

    let failed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Ok(QueueEvent::Failed(rec)) if rec.job_id == job.job_id => break rec,
                Ok(_) => continue,
                Err(e) => panic!("event error: {e}"),
            }
        }
    })
    .await
    .expect("did not receive Failed event");

    assert_eq!(failed.status, JobStatus::Error);
    let trace_path = Path::new(failed.trace_log.as_ref().expect("trace_log path"));
    assert!(trace_path.is_file());
    #[cfg(unix)]
    {
        let mode = fs::metadata(trace_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let trace_contents = fs::read_to_string(trace_path).unwrap();
    assert!(!trace_contents.contains(SECRET_COOKIE_TOKEN));

    assert!(queue1.shutdown(Duration::from_secs(3)).await);
    server_handle.abort();
}

#[tokio::test]
async fn late_subscriber_sees_last_queue_event() {
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, "http://127.0.0.1", 10);
    let (queue, _) = build_test_service(&cfg);
    let job = queue
        .enqueue_download(
            BOOK_ID,
            vec![DownloadFormat::Epub],
            None,
            &cfg.paths.output_dir,
            false,
        )
        .unwrap();
    let cancelled = queue.cancel_job(&job.job_id).unwrap().job.unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert_eq!(queue.subscribe_latest().borrow().as_ref(), Some(&cancelled));
    assert!(queue.shutdown(Duration::from_secs(2)).await);
}

#[test]
fn repeated_shutdown_waits_for_the_worker_even_after_timeout() {
    let tmp = TempDir::new().unwrap();
    let cfg = make_test_config(&tmp, "http://127.0.0.1", 10);
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let worker = runtime();
    let caller = runtime();
    let (queue, _) = {
        let _entered = worker.enter();
        build_test_service(&cfg)
    };
    // The worker has not been polled: a timeout must not release its lock.
    for _ in 0..2 {
        assert!(!caller.block_on(queue.shutdown(Duration::ZERO)));
    }
    assert!(worker.block_on(queue.shutdown(Duration::from_secs(2))));
    assert!(caller.block_on(queue.shutdown(Duration::from_secs(2))));
    let _entered = worker.enter();
    let (replacement, _) = build_test_service(&cfg);
    assert!(worker.block_on(replacement.shutdown(Duration::from_secs(2))));
}
