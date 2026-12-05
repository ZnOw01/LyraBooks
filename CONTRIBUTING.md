# Contributing to LyraBooks

Contributors must follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Prerequisites

LyraBooks is a cross-platform Rust workspace (`edition = "2024"`, `resolver = "3"`) built on [`anomalyco/rune`](https://github.com/anomalyco/rune) and `wreq` (`btls-sys`).

1. **Rust toolchain:**
   ```bash
   rustup toolchain install stable --component rustfmt,clippy
   ```
2. **Native build tools (`btls-sys` / `bindgen` and `rune` desktop libraries):**
   - **Linux (Debian/Ubuntu):**
     ```bash
     sudo apt-get install -y \
       clang cmake pkg-config \
       libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev \
       libxi-dev libxrandr-dev libfontconfig1-dev libdbus-1-dev \
       libgtk-3-dev libvulkan1 mesa-vulkan-drivers
     ```
   - **Linux (Arch):**
     ```bash
     sudo pacman -S --needed clang cmake pkgconf libxkbcommon wayland libx11 \
       libxcursor libxi libxrandr fontconfig dbus gtk3 vulkan-icd-loader
     ```
   - **macOS:**
     ```bash
     brew install cmake llvm
     export LIBCLANG_PATH="$(brew --prefix llvm)/lib"
     ```
   - **Windows (MSVC):**
     Install Visual Studio C++ Build Tools plus `cmake`, `llvm`, and `nasm`:
     ```powershell
     choco install cmake llvm nasm -y
     ```

## Data Safety & Public Repository Hygiene

- **Isolate all test and debug runs:** Never execute tests, scripts, or experimental builds against the repository `data/` directory or your real OS user config directory. Use temporary `HOME`, `LYRABOOKS_PATHS__DATA_DIR`, and `LYRABOOKS_PATHS__OUTPUT_DIR` paths.
- **Public repository hygiene:** Never include real names, local home directory paths, usernames, machine names, session cookies, or private keys in source code, tests, fixtures, documentation, or commit messages.
- **Security invariants:**
  - Plaintext session cookies must never appear in `Debug` output, logs, audit entries, or unencrypted SQLite columns.
  - Output directories and `.lyrabooks-staging` paths must remain confined under `OUTPUT_ROOT`.
  - Keep `crates/lyrabooks-i18n/locales/en.json` and `es.json` in 100% recursive key parity, including `_one` / `_other` plural pairs.

## Workspace Layout

- `crates/lyrabooks-core` — configuration, errors, validators, `OutputGuard`, `AuditLogger`, `SessionStore`, and `DownloadJobRepository`
- `crates/lyrabooks-api` — O'Reilly V2 API client, `WreqTransport`, SSRF and 403 guards
- `crates/lyrabooks-export` — HTML processor, EPUB 3 packager, and Typst PDF renderer
- `crates/lyrabooks-queue` — download orchestrator and persistent SQLite queue worker
- `crates/lyrabooks-i18n` — embedded `es` / `en` localization catalogs
- `crates/lyrabooks-app` — native Rune desktop application (`lyrabooks`) and headless scenes
- `packaging/` — Linux `.desktop`/`.svg` metadata and macOS `Info.plist` for release bundles

## Verification Workflow

Run all checks locally before opening a pull request:

```bash
# Formatting, strict Clippy, isolated workspace tests, and release build
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" HOME="$(mktemp -d)" cargo test --workspace
cargo build --release -p lyrabooks-app
```

### Headless UI & Scene Verification

Validate Rune UI changes using offline `--scene` fixtures and `scripts/e2e_flow.json` inside an isolated temporary directory:

```bash
TEST_RUN_DIR=$(mktemp -d)
export HOME="$TEST_RUN_DIR/home"
export LYRABOOKS_PATHS__DATA_DIR="$TEST_RUN_DIR/data"
export LYRABOOKS_PATHS__OUTPUT_DIR="$TEST_RUN_DIR/output"
mkdir -p "$HOME" "$LYRABOOKS_PATHS__DATA_DIR" "$LYRABOOKS_PATHS__OUTPUT_DIR" "$TEST_RUN_DIR/snaps"

./target/release/lyrabooks --list-scenes

for scene in session-empty search-results chapters-pdf queue-active settings-open lang-en lang-es; do
  ./target/release/lyrabooks --scene "$scene" --size 1280x820 --scale 2 --settle \
    --snap "$TEST_RUN_DIR/snaps/${scene}.png" \
    --tree "$TEST_RUN_DIR/snaps/${scene}.json"
done

./target/release/lyrabooks --scene session-empty --script scripts/e2e_flow.json \
  --size 1280x820 --scale 2 --settle \
  --snap "$TEST_RUN_DIR/snaps/e2e-end.png" \
  --tree "$TEST_RUN_DIR/snaps/e2e-end.json"
```

## CI & Release Workflows

- **CI (`.github/workflows/ci.yml`):** Runs `cargo fmt --check`, strict `clippy`, and headless smoke checks on `ubuntu-latest`, plus a 3-OS `cargo test --workspace` and `cargo build --release` matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`) that uploads per-OS build artifacts.
- **Release (`.github/workflows/release.yml`):** Triggers on `v*` tags or manual `workflow_dispatch` runs to package Linux `.AppImage` + `.tar.gz`, macOS `LyraBooks.app` `.dmg` + `.tar.gz`, and Windows `.exe` + `.zip` artifacts.

## Pull Requests

1. Branch from `LyraBooks` using a descriptive branch name (e.g., `feat/...` or `fix/...`).
2. Keep commits focused (`type(scope): subject`).
3. Ensure `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and isolated `cargo test --workspace` pass.
4. Document user-facing changes under `[Unreleased]` in `CHANGELOG.md`.
