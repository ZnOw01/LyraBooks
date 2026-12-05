# LyraBooks

Native desktop exporter for O'Reilly Learning books to EPUB 3 and PDF, built with Rust and [`anomalyco/rune`](https://github.com/anomalyco/rune).

[![CI](https://img.shields.io/github/actions/workflow/status/ZnOw01/LyraBooks/ci.yml?branch=LyraBooks&style=for-the-badge&logo=githubactions&logoColor=white&label=CI)](https://github.com/ZnOw01/LyraBooks/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/actions/workflow/status/ZnOw01/LyraBooks/release.yml?style=for-the-badge&logo=githubactions&logoColor=white&label=Release)](https://github.com/ZnOw01/LyraBooks/actions/workflows/release.yml)
[![Version](https://img.shields.io/badge/version-3.0.0-7C3AED?style=for-the-badge)](CHANGELOG.md)
[![Rust](https://img.shields.io/badge/Rust-2024_Edition-DEA584?style=for-the-badge&logo=rust&logoColor=black)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-3DA639?style=for-the-badge)](LICENSE)

> **Disclaimer:** LyraBooks is for personal and educational use only. By using it, you agree to the [O'Reilly Terms of Service](https://www.oreilly.com/terms/). The authors are not affiliated with O'Reilly Media and assume no liability for how the tool is used. Only export content you have legal access to.

## Supported Platforms & Release Artifacts

Prebuilt binaries and installers are built in [`.github/workflows/release.yml`](.github/workflows/release.yml) on `v*` tags and manual `workflow_dispatch` runs:

| Platform | Architecture | Artifacts |
| --- | --- | --- |
| **Linux** | `x86_64` | `LyraBooks-linux-x86_64.AppImage`, `LyraBooks-linux-x86_64.tar.gz` |
| **macOS** | `arm64` (Apple Silicon) | `LyraBooks-macos-arm64.dmg` (`LyraBooks.app`), `LyraBooks-macos-arm64.tar.gz` |
| **Windows** | `x86_64` | `lyrabooks-windows-x86_64.exe`, `LyraBooks-windows-x86_64.zip` |

## Features

- **Native GPU-rendered UI**: Built on `anomalyco/rune` (`wgpu` over Vulkan on Linux, Metal on macOS, D3D12 on Windows) with OKLCH light, dark, and system themes plus keyboard shortcuts (`Ctrl/Cmd+K`, `?` or `Ctrl/Cmd+/`, `Esc`).
- **EPUB 3 export**: Reflowable `.epub` packaging with uncompressed `mimetype` first, `META-INF/container.xml`, OPF 3.0 `content.opf`, `toc.ncx`, `nav.xhtml`, SVG-to-`<img>` conversion, CSS `content:url()` inlining, and cross-file `#fragment` resolution.
- **Pure-Rust Typst PDF export**: Print-quality single-book (`pdf`) and per-chapter (`pdf-chapters`) exports rendered in-process via `typst`, `typst-pdf`, and `typst-assets` with a sandboxed `TypstWorld` and zero external runtime tools.
- **Encrypted session vault**: SQLite cookie storage (`data/session.sqlite3`) encrypted with AES-256-GCM (`aesgcm:v1:`), key rotation (`LYRABOOKS_SESSION__OLD_ENCRYPTION_KEYS`), and transparent migration from legacy `fernet:v1:` rows and `data/cookies.json`.
- **O'Reilly V2 API & TLS impersonation**: Browser TLS/HTTP2 fingerprint impersonation via `wreq` and `wreq-util`, SSRF allowlist and redirect validation, rate limiting, and explicit 403 classification (`auth_required`, `upstream_blocked`, `session_rejected`).
- **Persistent download queue**: SQLite-backed job queue (`data/download_jobs.sqlite3`) with live progress updates, per-job cancellation, and automatic recovery of interrupted jobs across restarts.
- **Internationalization (`es` / `en`)**: Compile-time embedded localization catalogs with verified recursive key parity, pluralization, and `ErrorCode` translation.
- **Containment & audit integrity**: Output directories and `.lyrabooks-staging` publications confined under `OUTPUT_ROOT`, paired with a redacting HMAC-SHA256 hash-chained `audit.log`.

## Building from Source

### Prerequisites

All platforms require a stable Rust toolchain (`edition = "2024"`):

```bash
rustup toolchain install stable --component rustfmt,clippy
```

Platform-specific native build tools (required by `btls-sys` for `wreq` and desktop windowing for `rune`):

| Platform | Required tools & libraries |
| --- | --- |
| **Linux (Debian/Ubuntu)** | `clang`, `cmake`, `pkg-config`, `libxkbcommon-dev`, `libwayland-dev`, `libx11-dev`, `libxcursor-dev`, `libxi-dev`, `libxrandr-dev`, `libfontconfig1-dev`, `libdbus-1-dev`, `libgtk-3-dev`, `libvulkan1`, `mesa-vulkan-drivers` |
| **macOS** | Xcode Command Line Tools, `cmake`, `llvm` (`brew install cmake llvm`) |
| **Windows** | Visual Studio C++ Build Tools (MSVC), `cmake`, `llvm`, `nasm` (`choco install cmake llvm nasm -y`) |

### Build & Run

```bash
git clone -b LyraBooks https://github.com/ZnOw01/LyraBooks.git
cd LyraBooks
cargo build --release -p lyrabooks-app
cargo run --release -p lyrabooks-app
```

The release binary is written to `target/release/lyrabooks` (`target\release\lyrabooks.exe` on Windows).

## Cookie Setup

LyraBooks requires valid O'Reilly session cookies to search and export purchased or subscribed content:

1. Open LyraBooks and select **Configure cookies** in the Session card.
2. Paste a full browser cookie export (JSON array from EditThisCookie or Cookie-Editor, JSON object, or `Cookie: ...` header).
3. Select **Save cookies**. LyraBooks verifies the session against `/profile/` and rolls back automatically on failure.

Use a full browser cookie export rather than `document.cookie`, which cannot access the `HttpOnly` `orm-rt` refresh cookie. Cookies are stored encrypted in `data/session.sqlite3`; legacy `data/cookies.json` files are imported once and deleted after commit. Protect local backups and filesystem permissions for `data/session.sqlite3` and your OS user config directory.

## Architecture

LyraBooks is structured as a six-crate Cargo workspace. Core, API, export, queue, and localization crates have no dependency on `rune`.

```text
lyrabooks-core   (config, ErrorCode, validators, OutputGuard, AuditLogger, SessionStore, DownloadJobRepository)
   ▲            ▲            ▲
   │            │            │
lyrabooks-api   lyrabooks-export  lyrabooks-i18n
   ▲            ▲            ▲
   └─────┬──────┘            │
         │                   │
    lyrabooks-queue             │
         ▲                   │
         └─────────┬─────────┘
                   │
              lyrabooks-app     (Rune desktop binary + OKLCH theme + headless scenes & scripted harness)
```

| Crate | Responsibility |
| --- | --- |
| `lyrabooks-core` | `.env` / `LYRABOOKS_*` config, `ErrorCode` taxonomy, ISBN/URL/path validators, atomic `OutputGuard`, HMAC-SHA256 `AuditLogger`, AES-256-GCM + Fernet-migrating `SessionStore`, and SQLite `DownloadJobRepository` |
| `lyrabooks-api` | `UpstreamTransport` (`WreqTransport` for production Akamai TLS/HTTP2 impersonation, `ReqwestTransport` for local tests), SSRF allowlist & redirect guard, rate limiter, 403 classifier, and `Auth` / `Book` / `Chapters` / `Assets` services |
| `lyrabooks-export` | `HtmlProcessor`, `EpubGenerator` (EPUB 3 packaging and global `#fragment` resolution), and `PdfGenerator` (`typst` + `typst-pdf` + `typst-assets` sandboxed `TypstWorld`) |
| `lyrabooks-queue` | `DownloadOrchestrator` and `DownloadQueueService` with separate user-cancel and graceful-shutdown signals, startup `requeue_inflight` recovery, and progress notifications |
| `lyrabooks-i18n` | Embedded `en.json` and `es.json` catalogs, variable interpolation, pluralization, and localized error messages |
| `lyrabooks-app` | Native `rune` + `rune-kit` desktop binary (`lyrabooks`), OKLCH theme, preferences persistence, and deterministic headless `--scene` / `--script` verification |

## Configuration

Settings load from `.env` (via `dotenvy`) and process environment variables using [`.env.example`](.env.example) as a baseline. Both flat names and structured `LYRABOOKS_<GROUP>__<FIELD>` keys are supported:

| Group | Variables | Notes |
| --- | --- | --- |
| Environment | `ENVIRONMENT` | `development`, `production`, or `test` |
| Paths | `OUTPUT_DIR`, `OUTPUT_ROOT`, `DATA_DIR`, `SESSION_DB_FILE`, `COOKIES_FILE` | Downloads and folder picker targets are confined under `OUTPUT_ROOT` |
| Keys | `SESSION_ENCRYPTION_KEY`, `LYRABOOKS_SESSION__ENCRYPTION_KEY_FILE`, `LYRABOOKS_SESSION__OLD_ENCRYPTION_KEYS`, `AUDIT_HMAC_KEY` | Outside `production`, keys are generated once (`0600`) in the OS user config directory (`lyrabooks/`) |
| HTTP | `BASE_URL`, `IMPERSONATE`, `REQUEST_DELAY`, `REQUEST_TIMEOUT`, `REQUEST_RETRIES`, `REQUEST_TIMEOUT_SECONDS` | `IMPERSONATE=chrome` preserves Akamai-compatible browser TLS/HTTP2 fingerprints |
| Queue & Cache | `LYRABOOKS_QUEUE__MAX_QUEUED_JOBS`, `LYRABOOKS_QUEUE__TERMINAL_JOB_RETENTION`, `CACHE_MAXSIZE_*`, `CACHE_TTL_*` | Queue limits, terminal retention, and in-memory TTL caches |
| Audit & Logs | `AUDIT_ENABLED`, `AUDIT_LOG_FILE`, `AUDIT_RETENTION_DAYS`, `AUDIT_FSYNC_ENABLED`, `LOG_LEVEL`, `RUST_LOG` | Hash-chained audit log and `tracing` filter |

## Security Notes

- **Redaction**: Session cookies (`orm-jwt`, `orm-rt`, `_abck`, `bm_*`) and sensitive keys are redacted across `Debug` output, `tracing` logs, error traces, and `audit.log`.
- **Fail-closed production startup**: `ENVIRONMENT=production` refuses to start if explicit `SESSION_ENCRYPTION_KEY` (or `_FILE`) or `AUDIT_HMAC_KEY` (or `_FILE`) is absent.
- **Filesystem containment**: Staging directories (`.lyrabooks-staging/<job_id>`), chapter outputs, and atomic publication paths validate containment under `OUTPUT_ROOT` and reject path traversal or symlink escapes.
- **Akamai 403 classification**: Missing `orm-jwt`/`orm-rt` yields `auth_required`; HTML `"Access Denied"` blocks with an active session yield `upstream_blocked` without retrying; Akamai-only `_abck`/`bm_*` responses are never persisted into an empty session store.

## Verification & Headless UI Checks

Always run tests and headless scenes against isolated temporary directories so live `data/` and OS config directories remain untouched:

```bash
# Format, lint, isolated tests, and release build
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" HOME="$(mktemp -d)" cargo test --workspace
cargo build --release -p lyrabooks-app

# Headless scenes and scripted E2E flow
TEST_RUN_DIR=$(mktemp -d)
export HOME="$TEST_RUN_DIR/home"
export LYRABOOKS_PATHS__DATA_DIR="$TEST_RUN_DIR/data"
export LYRABOOKS_PATHS__OUTPUT_DIR="$TEST_RUN_DIR/output"
mkdir -p "$HOME" "$LYRABOOKS_PATHS__DATA_DIR" "$LYRABOOKS_PATHS__OUTPUT_DIR" "$TEST_RUN_DIR/snaps"

./target/release/lyrabooks --list-scenes
./target/release/lyrabooks --scene session-empty --size 1280x820 --scale 2 --settle \
  --snap "$TEST_RUN_DIR/snaps/session-empty.png" \
  --tree "$TEST_RUN_DIR/snaps/session-empty.json"
./target/release/lyrabooks --scene session-empty --script scripts/e2e_flow.json \
  --size 1280x820 --scale 2 --settle \
  --snap "$TEST_RUN_DIR/snaps/e2e-end.png" \
  --tree "$TEST_RUN_DIR/snaps/e2e-end.json"
```

Registered scenes: `session-empty`, `search-results`, `chapters-pdf`, `queue-active`, `settings-open`, `lang-en`, `lang-es`.

## Project Structure

```text
LyraBooks/
├── Cargo.toml                 Workspace manifest and Rune patch pins
├── Cargo.lock                 Locked dependency graph
├── .env.example               Environment configuration template
├── crates/
│   ├── lyrabooks-core/           Config, errors, crypto, SQLite stores, audit, OutputGuard
│   ├── lyrabooks-api/            O'Reilly V2 API client, wreq transport, SSRF & 403 guards
│   ├── lyrabooks-export/         HTML processor, EPUB 3 builder, Typst PDF generator
│   ├── lyrabooks-queue/          Download orchestrator and persistent SQLite queue worker
│   ├── lyrabooks-i18n/           Embedded es/en catalogs and error translator
│   └── lyrabooks-app/            Native Rune desktop app, views, OKLCH theme, headless scenes
├── packaging/
│   ├── linux/                 Desktop entry and SVG application icon for AppImage builds
│   └── macos/                 macOS application bundle Info.plist
├── scripts/
│   └── e2e_flow.json          Scripted headless Rune interaction sequence
├── .github/workflows/
│   ├── ci.yml                 Lint, headless smoke, and 3-OS build & test matrix
│   └── release.yml            Cross-platform release packaging (.AppImage, .dmg, .exe/.zip)
├── CONTRIBUTING.md            Contributor workflow and data-safety rules
├── CODE_OF_CONDUCT.md         Community guidelines
├── CHANGELOG.md               Release history
└── LICENSE                    MIT License
```

## Contributing & License

See [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). Inspired by [oreilly-ingest](https://github.com/Mosaibah/oreilly-ingest), [safaribooks](https://github.com/lorenzodifuccia/safaribooks), and [anomalyco/rune](https://github.com/anomalyco/rune). Licensed under the [MIT License](LICENSE).
