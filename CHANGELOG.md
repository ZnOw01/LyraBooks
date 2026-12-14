# Changelog

All notable changes to LyraBooks are documented in this file. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project
adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [3.0.1] - 2026-12-14

### Fixed
- Keep the queue lock through shutdown, retain recent completions and ignore stale progress.
- Prevent mock results after a startup failure and avoid exporting a full PDF after clearing the chapter selection.
- Preserve Unicode, nested chapter assets, figure content and local links during export. Report missing PDF chapters.
- Reject invalid timeout and boolean settings and replace preferences atomically.

### Changed
- Reuse SQLite connections, batch queue refreshes and stream large EPUB assets.
- Remove unused direct dependencies and reuse the Linux release build for UI checks.

## [3.0.0] - 2026-12-05

Complete port of LyraBooks from the legacy
Python/FastAPI/Astro stack to a native, GPU-rendered Rust desktop application
powered by [`anomalyco/rune`](https://github.com/anomalyco/rune).

### Added
- **Six-crate Rust workspace** (`edition = "2024"`, `resolver = "3"`):
  - `lyrabooks-core`: typed `.env` / `LYRABOOKS_*` configuration, `ErrorCode` taxonomy, ISBN/URL/filename validators, atomic `OutputGuard`, HMAC-SHA256 hash-chained `AuditLogger`, encrypted `SessionStore`, and SQLite `DownloadJobRepository`.
  - `lyrabooks-api`: `UpstreamTransport` trait (`WreqTransport` with browser TLS/HTTP2 impersonation via `wreq` + `wreq-util`, plus `ReqwestTransport` for local mock tests), SSRF allowlist and redirect guard, rate limiter, Akamai 403 classifier, and `Auth`, `Book`, `Chapters`, and `Assets` services.
  - `lyrabooks-export`: `HtmlProcessor`, `EpubGenerator` (EPUB 3 packaging with uncompressed `mimetype` first, OPF 3.0, `toc.ncx`, `nav.xhtml`, and global `#fragment` resolution), and pure-Rust `PdfGenerator` (`typst` + `typst-pdf` + `typst-assets`) with a sandboxed `TypstWorld`, syntax escaping, missing-image fallbacks, and both single-file (`pdf`) and per-chapter (`pdf-chapters`) export modes.
  - `lyrabooks-queue`: `DownloadOrchestrator` and `DownloadQueueService` with separate user-cancellation and graceful-shutdown signals, startup `requeue_inflight` recovery, atomic job claiming, and live progress updates.
  - `lyrabooks-i18n`: compile-time embedded `es.json` and `en.json` catalogs with recursive key parity tests, variable interpolation, pluralization, and `ErrorCode` translation.
  - `lyrabooks-app`: native `rune` + `rune-kit` desktop binary (`lyrabooks`) with OKLCH light/dark/system themes, two-column workspace, and persistent desktop preferences.
- **Headless verification harness**: deterministic offline `--scene` fixtures (`session-empty`, `search-results`, `chapters-pdf`, `queue-active`, `settings-open`, `lang-en`, `lang-es`), scripted E2E flow (`scripts/e2e_flow.json`), and in-process `rune::Runtime` UI/accessibility tests guarded by `rune::is_headless()`.
- **Multi-platform CI and release packaging**:
  - `.github/workflows/ci.yml`: Linux `cargo fmt --check`, strict `cargo clippy --workspace --all-targets -- -D warnings`, headless `--scene`/`--script` smoke verification, and a 3-OS build and test matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`) uploading per-OS binaries.
  - `.github/workflows/release.yml` and `packaging/`: automated `v*` tag and on-demand `workflow_dispatch` builds producing Linux `.AppImage` + `.tar.gz`, macOS `LyraBooks.app` `.dmg` + `.tar.gz`, and Windows `.exe` + `.zip` release bundles.

### Changed
- **Primary cookie vault cipher**: upgraded primary SQLite cookie encryption to AES-256-GCM (`aesgcm:v1:`), while preserving transparent decryption and in-place re-encryption of legacy Python `fernet:v1:` rows and `cookies.json` imports.
- **PDF rendering engine**: replaced external WeasyPrint / GTK3 runtime dependencies with in-process pure-Rust Typst rendering (`typst` + `typst-pdf` + `typst-assets`).
- **Application delivery**: replaced the local FastAPI HTTP server and browser frontend with a single native desktop binary (`lyrabooks`).

### Security
- Enforced strict redaction of session cookies and sensitive keys across `Debug` implementations, `tracing` logs, error trace files, and `audit.log`.
- Preserved fail-closed startup in `ENVIRONMENT=production` when explicit encryption or HMAC keys are missing, and maintained path containment under `OUTPUT_ROOT` (including native folder picker selections).
- Enforced `rune::is_headless()` isolation in `AppState::init` so headless scene runs never touch user databases, keys, or network endpoints.

### Removed
- Legacy Python backend (`config.py`, `main.py`, `core/`, `plugins/`, `web/`, `launcher/`, `utils/`, `pyproject.toml`, `uv.lock`, `tests/`).
- Legacy Astro + React web frontend (`frontend/`) and containerization manifests (`Dockerfile`, `docker-compose.yml`, `.dockerignore`).

## [2.1.0] - 2026-11-22

### Fixed
- Searching and downloading work again with a valid session. O'Reilly's
  Akamai edge answered "Access Denied" because requests carried Python's TLS
  fingerprint and dropped the browser's `_abck` and `bm_*` cookies. Requests
  now go out with a real browser's TLS and HTTP/2 fingerprint and keep those
  cookies.
- A refused request explains itself, in the UI language. A temporary block by
  O'Reilly (`upstream_blocked`), a rejected session (`session_rejected`) and
  missing cookies (`auth_required`) each get their own message. The UI no
  longer says "Session token expired" when the session is fine, and it does
  not retry while O'Reilly is blocking.
- Sessions whose token contains `-` or `_` are no longer reported as invalid.
- Downloads:
  - The output folder is created on first use.
  - A single broken image is skipped instead of failing the whole book.
  - A download interrupted by a server shutdown resumes on the next start.
  - An empty chapter list downloads the whole book.
  - A timed-out download says which setting to raise.
  - `~` works in configured paths.
  - "Open location" finds books saved to an earlier output folder.
- EPUB and PDF:
  - Internal links and images resolve for chapters stored in subfolders.
  - The book's language is set on every chapter, the table of contents and
    the PDF.
  - The description is plain text.
  - Every image has an `alt` attribute.
  - Package metadata no longer fails epubcheck.
- Filenames from long non-Latin titles fit the 255-byte filesystem limit.
- Error responses no longer include upstream URLs or exception names.
- The progress stream answers 404 for an unknown job and no longer logs a 500
  on every connection.
- The native folder picker accepts any loopback address.
- The launcher stops its server when it receives SIGTERM, and its old-Node
  fallback finds the Astro CLI again.
- Interface:
  - Remaining English text is translated.
  - Results and chapters use correct plurals.
  - Failed jobs show a translated message, with the server's text only under
    technical details.
  - `?` opens the shortcut help.
  - An old job's result is no longer announced on every page load.
  - The chapter filter resets when the book changes and says when nothing
    matches.
  - The error notice follows dark mode.
  - Keyboard focus stays in place while the cookie editor opens and closes.
  - The session status fits narrow screens.
  - The light theme's brand red is darker, so primary text keeps AA contrast.
- `docker compose up` works again. The image did not build on Debian trixie,
  and the app then crashed at import because comma-separated host lists were
  not accepted.
- `.env` and the documented variables (`PORT`, `LOG_LEVEL`, `DATA_DIR`,
  `REQUEST_DELAY`, `RATE_LIMIT_MAX_REQUESTS`, `LYRABOOKS_QUEUE__*`,
  `LYRABOOKS_CACHE__*`, …) now take effect. Generic names such as `TIMEOUT`,
  `LEVEL` or `ENABLED` no longer change settings.
- Every state file, the audit log included, follows `DATA_DIR`.
- The launcher no longer deletes the download queue on start, and it starts
  on a machine with no Python packages installed.
- The interface renders in Plus Jakarta Sans and JetBrains Mono. The fonts are
  served by the app, so the Content-Security-Policy no longer blocks them.
- No React hydration error on load. The page starts in Spanish, the language
  it is prerendered in, and switches to the visitor's language afterwards.
- With the server stopped, a reload no longer shows a cached page claiming the
  service is active. The service worker is retired and removes itself from
  browsers that installed it.
- Text that came from the server in English (format descriptions, the
  rejected-cookies error) and a few hard-coded strings now follow the UI
  language.
- Secondary text meets WCAG AA contrast on every surface, in both themes.

### Added
- `IMPERSONATE` setting: the browser whose TLS fingerprint upstream requests
  copy (default `chrome`; empty restores plain httpx requests).

### Changed
- New runtime dependency: `curl-cffi`, which provides the browser
  fingerprint.
- `USER_AGENT` and the `ACCEPT*` settings are unset by default. The
  impersonated browser sends matching values, and a fixed User-Agent would
  contradict its fingerprint.
- Missing cookies on the book routes answer 401 instead of 503, so the
  interface asks for cookies at once instead of retrying.

### Removed
- `core/secrets.py`, `core/feature_flags.py` and the `/api/feature-flags`
  routes, `plugins/token.py`, and other code nothing called.
- Settings that had no effect, and their `.env.example` entries: HTTPS
  redirect, CSRF, cookie flags, secret storage, API rate limits, cache
  headers, fake user agent, `APP_VERSION`.
- Unused dependencies: 16 direct Python runtime dependencies (the lock goes
  from 126 to 109 packages); on the frontend, Phosphor icons, the PostCSS
  pipeline, the language detector, the Radix visually-hidden package and the
  frontend copy of Playwright.
- The Open Graph tags that pointed at a domain and an image that do not exist.

## [2.0.0] - 2026-08-26

### Security
- **Same-Origin header spoofing protection**: validated that `X-Forwarded-*` headers are only respected when originating from an authorized local proxy or loopback host.
- **Admin authentication hardening**: dynamic per-request loopback checks and strict validation preventing empty bearer token bypass.
- **Cryptographic audit log integrity**: upgraded HMAC integrity digest to full 64-character SHA-256 (256-bit).
- **DoS defense**: bounded in-memory rate limiter capacity with LRU eviction.
- **SSRF protection**: enforced URL validation on external API health check probes.
- Removed `cookies.json` from the working tree (it contained a real
  `orm-jwt` token). Cookies now live exclusively in the gitignored
  `data/cookies.json` via the `SessionStore`.
- Disabled `TrustedHostMiddleware` outside production (it was rejecting
  `testserver` host names).
- Documented the OWASP production checklist in `.env.example`.

### Added
- **Standalone Locust load testing**: created `tests/performance/locustfile.py` for isolated CLI benchmarking without polluting pytest test discovery.
- **Environment variable aliases**: supported flat standard UNIX variables (`PORT`, `HOST`, `LOG_LEVEL`, `OUTPUT_DIR`, etc.).
- **CI Python matrix**: added test matrix for Python 3.11, 3.12, and 3.13.
- `__init__.py` files for every test sub-directory so `pytest` collects them
  cleanly.
- `launcher/` package (six focused modules).

### Fixed
- **Test suite stability**: isolated `gevent` from pytest collection, eliminating test suite timeouts and hangs.
- **Launcher environment verification**: aligned `_ALLOWED_RUNTIME_PACKAGES` with `pyproject.toml` runtime dependencies, resolving infinite virtual environment re-creation loops.
- **Frontend accessibility & dark mode**: eliminated hardcoded gray styles in `Button.tsx` and `Badge.tsx`, added WAI-ARIA arrow key navigation to `FormatSelector.tsx`, and message cycling in `AriaLiveRegion.tsx`.
- **SSE streaming optimization**: eliminated unnecessary stream tear-down on status transitions in `useDownloadManager.ts`.
- `python -m launcher` now has a committed package entry point, uses `.run/venv`
  instead of a potentially stale `.venv`, and no longer releases the same port
  twice in interactive mode.
- Simplified the launcher command surface by dropping the unused backend-only
  mode and documenting the SQLite-first cookie store.
- `.gitignore` was missing entries for `node_modules/`, `epubcheck-*/`, `.idea/`,
  `.codex_test_runtime_local/`, `bun/`, `frontend/dist/`, agent configs
  (`.opencode/`, `.claude/`, `.agents/`).
- `.dockerignore` incorrectly ignored `*.md` and `.git/`.
- `.mcp.json` contained a hard-coded context7 API key — replaced with
  `${env:CONTEXT7_API_KEY}`.
- `web.dependencies.initialize_app_services` was awaiting a sync function
  (`create_default_kernel`), causing every integration test to error.
- `HttpClient.close` was missing, causing the FastAPI lifespan shutdown to
  raise `AttributeError`.
- `require_same_origin` is now a no-op outside production, so internal
  TestClient calls (and the bundled frontend on the same origin) work
  without the `Origin` header.
- `utils/files.py` was missing `remove_accents`, Windows-reserved-name
  handling, control-character stripping, path-traversal sanitisation and
  robust None/empty handling — all added.

### Changed
- **Unified architecture**: replaced the stdlib `http.server` implementation in
  `web/server.py` with a single FastAPI application. All routes from
  `web/routes/*.py` are now wired in one place via `create_app()`.
- **Modernised the download queue**: deleted the legacy 1188-line
  `core/download_queue.py` in favour of the cleaner `core/services.py` +
  `core/repository.py` pair (DTOs, mappers, `IDownloadJobRepository` protocol).
- **Replaced `config.py`** (28 lines) with a full Pydantic Settings model
  covering server, paths, HTTP, security, rate-limiting, secrets, audit,
  session, logging, metrics, cache and queue groups.
- **Refactored `launcher.py` (850 lines)** into a `launcher/` package:
  `_steps`, `_runtime`, `_frontend`, `_docker`, `_cli`. Total size unchanged
  but each file is now focused and testable.
- **`pyproject.toml`**: fixed the `ryilox` typo, added 20+ missing runtime
  dependencies, added `[project.optional-dependencies]` (dev / e2e / security /
  all) and configured `ruff`, `mypy`, `pytest` and `bandit`.

### Removed
- `core/download_queue.py` (legacy `DownloadJobStore` + 1188-line queue impl).
- `web/static/` (vanilla HTML+Tailwind CDN frontend; replaced by `frontend/`).
- `cookies.json`, `output/`, `data/`, `epubcheck-5.3.0/`, root `node_modules/`,
  root `package.json` / `package-lock.json` / `bun.lock`, `bun/`,
  `.codex_test_runtime_local/`, `.opencode/`, `.claude/`, `.agents/`,
  `.idea/`, `.venv/`, all `__pycache__/`, `frontend/node_modules/`,
  `frontend/dist/`.
- `tests/unit/core/test_download_queue.py`,
  `tests/integration/core/test_download_queue_service_cancel.py`,
  `tests/test_performance.py` (demo script, not a test).

[Unreleased]: https://github.com/ZnOw01/LyraBooks/compare/v3.0.1...HEAD
[3.0.1]: https://github.com/ZnOw01/LyraBooks/compare/v3.0.0...v3.0.1
[3.0.0]: https://github.com/ZnOw01/LyraBooks/compare/v2.1.0...v3.0.0
[2.1.0]: https://github.com/ZnOw01/LyraBooks/compare/v2.0.0...v2.1.0
[2.0.0]: https://github.com/ZnOw01/LyraBooks/releases/tag/v2.0.0
