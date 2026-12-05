//! Encrypted SQLite-backed O'Reilly session cookie vault with AES-256-GCM,
//! legacy Python Fernet decryption/re-encryption, key rotation, and cookie format normalization.

use crate::config::{SessionSettings, ensure_secure_dir, set_mode_0600};
use crate::error::{ErrorCode, LyraBooksError, LyraBooksResult};
use crate::models::CookieRecord;
use aes::Aes128;
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, Generate, Key, KeyInit},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD},
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

const AESGCM_PREFIX: &str = "aesgcm:v1:";
const FERNET_PREFIX: &str = "fernet:v1:";
const FERNET_VERSION: u8 = 0x80;

type HmacSha256 = Hmac<Sha256>;
type Aes128CbcDec = cbc::Decryptor<Aes128>;

#[derive(Clone)]
struct CookieCipher {
    primary: [u8; 32],
    fallback_keys: Vec<[u8; 32]>,
}

impl fmt::Debug for CookieCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieCipher")
            .field("primary", &"[REDACTED]")
            .field("fallback_keys_count", &self.fallback_keys.len())
            .finish()
    }
}

impl CookieCipher {
    fn from_settings(settings: &SessionSettings) -> LyraBooksResult<Self> {
        let primary_raw = match (&settings.encryption_key, &settings.encryption_key_file) {
            (Some(k), _) => k.clone(),
            (None, Some(path)) => {
                if !path.is_file() {
                    return Err(LyraBooksError::new(
                        ErrorCode::CookiesSaveFailed,
                        format!(
                            "Session encryption key file does not exist: {}",
                            path.display()
                        ),
                    ));
                }
                fs::read_to_string(path)?.trim().to_owned()
            }
            (None, None) => {
                return Err(LyraBooksError::new(
                    ErrorCode::CookiesSaveFailed,
                    "Session encryption key is required",
                ));
            }
        };

        let primary = decode_32_byte_key(&primary_raw)?;
        let mut fallback_keys = Vec::with_capacity(settings.old_encryption_keys.len());
        for old in &settings.old_encryption_keys {
            fallback_keys.push(decode_32_byte_key(old)?);
        }

        Ok(Self {
            primary,
            fallback_keys,
        })
    }

    fn encrypt(&self, plaintext: &str) -> LyraBooksResult<String> {
        let key = Key::<Aes256Gcm>::from(self.primary);
        let cipher = Aes256Gcm::new(&key);
        let nonce = Nonce::generate();
        let ciphertext = cipher.encrypt(&nonce, plaintext.as_bytes()).map_err(|_| {
            LyraBooksError::new(ErrorCode::CookiesSaveFailed, "AES-GCM encryption failed")
        })?;

        let mut payload = Vec::with_capacity(12 + ciphertext.len());
        payload.extend_from_slice(nonce.as_slice());
        payload.extend_from_slice(&ciphertext);
        Ok(format!(
            "{AESGCM_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(payload)
        ))
    }

    /// Decrypt `stored` and indicate whether it should be transparently re-encrypted
    /// using the primary AES-256-GCM key (`true` for `fernet:v1:`, fallback keys, or plaintext).
    fn decrypt_with_reencrypt_flag(&self, stored: &str) -> LyraBooksResult<(String, bool)> {
        if let Some(b64) = stored.strip_prefix(AESGCM_PREFIX) {
            let raw = decode_b64_flexible(b64).map_err(|_| {
                LyraBooksError::new(
                    ErrorCode::CookiesSaveFailed,
                    "Corrupt encrypted cookie payload",
                )
            })?;
            if raw.len() < 12 + 16 {
                return Err(LyraBooksError::new(
                    ErrorCode::CookiesSaveFailed,
                    "Encrypted cookie payload too short",
                ));
            }
            let (nonce_bytes, ct) = raw.split_at(12);
            if let Ok(pt) = decrypt_aes_gcm(&self.primary, nonce_bytes, ct) {
                return Ok((pt, false));
            }
            for key in &self.fallback_keys {
                if let Ok(pt) = decrypt_aes_gcm(key, nonce_bytes, ct) {
                    return Ok((pt, true));
                }
            }
            return Err(LyraBooksError::new(
                ErrorCode::CookiesSaveFailed,
                "Stored cookie cannot be decrypted with configured keys",
            ));
        }

        if let Some(token) = stored.strip_prefix(FERNET_PREFIX) {
            if let Ok(pt) = decrypt_fernet(&self.primary, token) {
                return Ok((pt, true));
            }
            for key in &self.fallback_keys {
                if let Ok(pt) = decrypt_fernet(key, token) {
                    return Ok((pt, true));
                }
            }
            return Err(LyraBooksError::new(
                ErrorCode::CookiesSaveFailed,
                "Stored legacy Fernet cookie cannot be decrypted with configured keys",
            ));
        }

        // Plaintext legacy row -> caller should encrypt in place.
        Ok((stored.to_owned(), true))
    }
}

fn decrypt_aes_gcm(
    key_bytes: &[u8; 32],
    nonce_bytes: &[u8],
    ciphertext: &[u8],
) -> LyraBooksResult<String> {
    let key = Key::<Aes256Gcm>::from(*key_bytes);
    let cipher = Aes256Gcm::new(&key);
    let mut nonce_arr = [0u8; 12];
    nonce_arr.copy_from_slice(nonce_bytes);
    let nonce = Nonce::from(nonce_arr);
    let plaintext = cipher.decrypt(&nonce, ciphertext).map_err(|_| {
        LyraBooksError::new(ErrorCode::CookiesSaveFailed, "AES-GCM decryption failed")
    })?;
    String::from_utf8(plaintext).map_err(|_| {
        LyraBooksError::new(
            ErrorCode::CookiesSaveFailed,
            "Decrypted cookie is not UTF-8",
        )
    })
}

/// Decrypt a Python `cryptography.fernet.Fernet` token:
/// - 32-byte key: `signing_key = key[0..16]`, `enc_key = key[16..32]`
/// - Token layout: `version (1B = 0x80) || timestamp (8B) || iv (16B) || ct (16*N) || hmac (32B)`
fn decrypt_fernet(key: &[u8; 32], token_b64: &str) -> LyraBooksResult<String> {
    let raw = decode_b64_flexible(token_b64)
        .map_err(|_| LyraBooksError::new(ErrorCode::CookiesSaveFailed, "Invalid Fernet base64"))?;
    if raw.len() < 1 + 8 + 16 + 16 + 32 {
        return Err(LyraBooksError::new(
            ErrorCode::CookiesSaveFailed,
            "Invalid Fernet token length",
        ));
    }
    if raw[0] != FERNET_VERSION {
        return Err(LyraBooksError::new(
            ErrorCode::CookiesSaveFailed,
            "Unsupported Fernet version",
        ));
    }

    let (signed_part, mac_bytes) = raw.split_at(raw.len() - 32);
    let signing_key = &key[..16];
    let enc_key: [u8; 16] = key[16..32]
        .try_into()
        .map_err(|_| LyraBooksError::internal("key slice length"))?;

    let mut mac = HmacSha256::new_from_slice(signing_key)
        .map_err(|_| LyraBooksError::new(ErrorCode::CookiesSaveFailed, "HMAC init failed"))?;
    mac.update(signed_part);
    mac.verify_slice(mac_bytes).map_err(|_| {
        LyraBooksError::new(
            ErrorCode::CookiesSaveFailed,
            "Fernet HMAC verification failed",
        )
    })?;

    let iv: [u8; 16] = raw[9..25]
        .try_into()
        .map_err(|_| LyraBooksError::internal("iv slice length"))?;
    let mut buf = raw[25..raw.len() - 32].to_vec();
    if buf.is_empty() || buf.len() % 16 != 0 {
        return Err(LyraBooksError::new(
            ErrorCode::CookiesSaveFailed,
            "Invalid Fernet ciphertext alignment",
        ));
    }
    let pt = Aes128CbcDec::new(&enc_key.into(), &iv.into())
        .decrypt_padded::<Pkcs7>(&mut buf)
        .map_err(|_| {
            LyraBooksError::new(ErrorCode::CookiesSaveFailed, "Fernet PKCS7 decrypt failed")
        })?;
    String::from_utf8(pt.to_vec()).map_err(|_| {
        LyraBooksError::new(
            ErrorCode::CookiesSaveFailed,
            "Fernet plaintext is not UTF-8",
        )
    })
}

fn decode_32_byte_key(raw: &str) -> LyraBooksResult<[u8; 32]> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16).map_err(|_| {
                LyraBooksError::new(ErrorCode::CookiesSaveFailed, "Invalid hex key")
            })?;
        }
        return Ok(out);
    }
    if let Ok(bytes) = decode_b64_flexible(trimmed)
        && bytes.len() == 32
    {
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        return Ok(out);
    }
    Err(LyraBooksError::new(
        ErrorCode::CookiesSaveFailed,
        "Invalid session encryption key (expected 32-byte base64url or 64-char hex)",
    ))
}

fn decode_b64_flexible(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    let stripped = s.trim().trim_end_matches('=');
    URL_SAFE_NO_PAD
        .decode(stripped)
        .or_else(|_| URL_SAFE.decode(s.trim()))
        .or_else(|_| STANDARD.decode(s.trim()))
}

/// Encrypted SQLite-backed session cookie store.
pub struct SessionStore {
    db_path: PathBuf,
    legacy_cookies_file: PathBuf,
    cipher: CookieCipher,
    lock: Mutex<()>,
    legacy_migration_attempted: Mutex<bool>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionStore")
            .field("db_path", &self.db_path)
            .field("legacy_cookies_file", &self.legacy_cookies_file)
            .field("cipher", &self.cipher)
            .finish()
    }
}

impl SessionStore {
    /// Open (or create) the encrypted session SQLite database at `db_path`.
    /// Immediately encrypts any plaintext rows found on disk and secures file mode `0600`.
    pub fn open(
        db_path: impl Into<PathBuf>,
        legacy_cookies_file: impl Into<PathBuf>,
        settings: &SessionSettings,
    ) -> LyraBooksResult<Self> {
        let db_path = db_path.into();
        let legacy_cookies_file = legacy_cookies_file.into();
        let cipher = CookieCipher::from_settings(settings)?;

        if let Some(parent) = db_path.parent() {
            ensure_secure_dir(parent)?;
        }

        let store = Self {
            db_path,
            legacy_cookies_file,
            cipher,
            lock: Mutex::new(()),
            legacy_migration_attempted: Mutex::new(false),
        };
        store.initialize()?;
        Ok(store)
    }

    fn connect(&self) -> LyraBooksResult<Connection> {
        let conn = Connection::open(&self.db_path).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::CookiesSaveFailed,
                format!("Failed to open session database: {e}"),
            )
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=30000;
             PRAGMA synchronous=NORMAL;",
        )?;
        Ok(conn)
    }

    fn initialize(&self) -> LyraBooksResult<()> {
        let _guard = self.lock.lock();
        let mut conn = self.connect()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_cookie_records (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                value TEXT NOT NULL,
                domain TEXT,
                path TEXT NOT NULL DEFAULT '/',
                secure INTEGER NOT NULL DEFAULT 0,
                http_only INTEGER NOT NULL DEFAULT 0,
                expires INTEGER,
                same_site TEXT,
                updated_at REAL NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_session_cookie_unique
            ON session_cookie_records(name, COALESCE(domain, ''), path);
            CREATE INDEX IF NOT EXISTS idx_session_cookie_name
            ON session_cookie_records(name);",
        )?;

        // Encrypt any plaintext rows or re-encrypt legacy Fernet rows if readable.
        let rows: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare("SELECT id, value FROM session_cookie_records WHERE value NOT LIKE ?1")?;
            let prefix_like = format!("{AESGCM_PREFIX}%");
            stmt.query_map([prefix_like], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };

        if !rows.is_empty() {
            let tx = conn.transaction()?;
            {
                let mut update_stmt =
                    tx.prepare("UPDATE session_cookie_records SET value = ?1 WHERE id = ?2")?;
                for (id, raw_val) in rows {
                    if let Ok((pt, true)) = self.cipher.decrypt_with_reencrypt_flag(&raw_val) {
                        let enc = self.cipher.encrypt(&pt)?;
                        update_stmt.execute(params![enc, id])?;
                    } else if !raw_val.starts_with(AESGCM_PREFIX)
                        && !raw_val.starts_with(FERNET_PREFIX)
                    {
                        let enc = self.cipher.encrypt(&raw_val)?;
                        update_stmt.execute(params![enc, id])?;
                    }
                }
            }
            tx.commit()?;
        }

        set_mode_0600(&self.db_path)?;
        Ok(())
    }

    /// Replace all stored cookies with `records` inside an atomic transaction.
    pub fn replace_cookie_records(&self, records: &[CookieRecord]) -> LyraBooksResult<usize> {
        let deduped = dedupe_cookie_records(records.to_vec());
        let now = now_unix_f64();
        let _guard = self.lock.lock();
        let mut conn = self.connect()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM session_cookie_records", [])?;
        if !deduped.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO session_cookie_records(
                    name, value, domain, path, secure, http_only, expires, same_site, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for c in &deduped {
                let enc = self.cipher.encrypt(&c.value)?;
                stmt.execute(params![
                    c.name,
                    enc,
                    c.domain,
                    c.path,
                    i32::from(c.secure),
                    i32::from(c.http_only),
                    c.expires,
                    c.same_site,
                    now,
                ])?;
            }
        }
        tx.commit()?;
        set_mode_0600(&self.db_path)?;
        Ok(deduped.len())
    }

    /// Parse and replace all stored cookies from a raw string payload (JSON or `Cookie:` header).
    pub fn save_payload(&self, raw_payload: &str) -> LyraBooksResult<usize> {
        let records = normalize_cookie_records_payload(raw_payload)?;
        if records.is_empty() {
            return Err(LyraBooksError::new(
                ErrorCode::InvalidCookiesPayload,
                "No valid cookies found in payload",
            ));
        }
        self.replace_cookie_records(&records)
    }

    /// Load all non-expired cookie records, ordered by domain specificity.
    /// Transparently re-encrypts any legacy `fernet:v1:` or rotated-key rows to `aesgcm:v1:`.
    pub fn get_cookie_records(&self) -> LyraBooksResult<Vec<CookieRecord>> {
        let now = now_unix_i64();
        let _guard = self.lock.lock();
        let mut conn = self.connect()?;

        struct RawRow {
            id: i64,
            name: String,
            value: String,
            domain: Option<String>,
            path: String,
            secure: i64,
            http_only: i64,
            expires: Option<i64>,
            same_site: Option<String>,
        }

        let rows: Vec<RawRow> = {
            let mut stmt = conn.prepare(
                "SELECT id, name, value, domain, path, secure, http_only, expires, same_site
                 FROM session_cookie_records
                 WHERE expires IS NULL OR expires > ?1
                 ORDER BY
                     CASE WHEN domain IS NULL OR domain = '' THEN 1 ELSE 0 END,
                     LENGTH(COALESCE(domain, '')) DESC,
                     path ASC,
                     name ASC",
            )?;
            stmt.query_map([now], |r| {
                Ok(RawRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    value: r.get(2)?,
                    domain: r.get(3)?,
                    path: r.get(4)?,
                    secure: r.get(5)?,
                    http_only: r.get(6)?,
                    expires: r.get(7)?,
                    same_site: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let mut records = Vec::with_capacity(rows.len());
        let mut to_reencrypt: Vec<(i64, String)> = Vec::new();

        for row in rows {
            let (decrypted, needs_reencrypt) =
                self.cipher.decrypt_with_reencrypt_flag(&row.value)?;
            if needs_reencrypt {
                let fresh = self.cipher.encrypt(&decrypted)?;
                to_reencrypt.push((row.id, fresh));
            }
            records.push(CookieRecord {
                name: row.name,
                value: decrypted,
                domain: row
                    .domain
                    .map(|d| d.to_ascii_lowercase())
                    .filter(|d| !d.is_empty()),
                path: if row.path.is_empty() {
                    "/".to_owned()
                } else {
                    row.path
                },
                secure: row.secure != 0,
                http_only: row.http_only != 0,
                expires: row.expires,
                same_site: row.same_site.filter(|s| !s.is_empty()),
            });
        }

        if !to_reencrypt.is_empty() {
            let tx = conn.transaction()?;
            {
                let mut stmt =
                    tx.prepare("UPDATE session_cookie_records SET value = ?1 WHERE id = ?2")?;
                for (id, enc) in to_reencrypt {
                    stmt.execute(params![enc, id])?;
                }
            }
            tx.commit()?;
        }

        Ok(records)
    }

    /// Return `{name: value}` map of active cookies.
    pub fn get_cookies_map(&self) -> LyraBooksResult<HashMap<String, String>> {
        let records = self.get_cookie_records()?;
        Ok(records.into_iter().map(|c| (c.name, c.value)).collect())
    }

    /// True if stored non-expired cookies include a real O'Reilly session (`orm-jwt` or `orm-rt`).
    /// Akamai-only cookies (`_abck`, `bm_*`) return `false`.
    pub fn has_session_cookies(&self) -> LyraBooksResult<bool> {
        let now = now_unix_i64();
        let _guard = self.lock.lock();
        let conn = self.connect()?;
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM session_cookie_records
                 WHERE name IN ('orm-jwt', 'orm-rt')
                   AND (expires IS NULL OR expires > ?1)
                 LIMIT 1",
                [now],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Load cookie records, performing one-time migration from legacy SQLite/JSON stores if empty.
    pub fn load_cookie_records(&self, migrate_legacy: bool) -> LyraBooksResult<Vec<CookieRecord>> {
        let existing = self.get_cookie_records()?;
        if !migrate_legacy {
            return Ok(existing);
        }
        {
            let mut attempted = self.legacy_migration_attempted.lock();
            if *attempted || !existing.is_empty() {
                *attempted = true;
                return Ok(existing);
            }
            *attempted = true;
        }

        // 1. Legacy `session_cookies` table in current DB
        let mut legacy_records = self.read_legacy_table_in_current_db()?;

        // 2. External legacy SQLite file or JSON/Cookie-header file
        if legacy_records.is_empty() && self.legacy_cookies_file.is_file() {
            if is_sqlite_path(&self.legacy_cookies_file) {
                legacy_records = read_legacy_sqlite(&self.legacy_cookies_file);
            }
            if legacy_records.is_empty() {
                legacy_records = read_legacy_json_file(&self.legacy_cookies_file);
            }
        }

        if legacy_records.is_empty() {
            return Ok(existing);
        }

        self.replace_cookie_records(&legacy_records)?;

        {
            let _guard = self.lock.lock();
            let conn = self.connect()?;
            let _ = conn.execute("DROP TABLE IF EXISTS session_cookies", []);
        }

        if let (Ok(legacy_can), Ok(db_can)) = (
            fs::canonicalize(&self.legacy_cookies_file),
            fs::canonicalize(&self.db_path),
        ) && legacy_can != db_can
            && let Err(err) = fs::remove_file(&self.legacy_cookies_file)
        {
            tracing::warn!(
                error = %err,
                "Encrypted cookie migration succeeded but legacy file could not be removed"
            );
        }

        self.get_cookie_records()
    }

    /// Persist `Set-Cookie` captures ONLY when a real O'Reilly session (`orm-jwt` or `orm-rt`)
    /// is already stored or present in the captured set. Returns `true` if persisted.
    pub fn merge_set_cookies(&self, captured: &[CookieRecord]) -> LyraBooksResult<bool> {
        if captured.is_empty() {
            return Ok(false);
        }
        let now = now_unix_i64();
        let existing = self.get_cookie_records()?;
        let has_existing_session = existing
            .iter()
            .any(|c| is_session_cookie_name(&c.name) && !c.value.is_empty());
        let has_captured_session = captured.iter().any(|c| {
            is_session_cookie_name(&c.name)
                && !c.value.is_empty()
                && c.expires.is_none_or(|exp| exp > now)
        });
        if !has_existing_session && !has_captured_session {
            return Ok(false);
        }

        let expired_names: HashSet<String> = captured
            .iter()
            .filter(|c| c.expires.is_some_and(|exp| exp <= now))
            .map(|c| c.name.clone())
            .collect();

        let mut merged: HashMap<(String, String, String), CookieRecord> = existing
            .into_iter()
            .map(|c| {
                let k = (
                    c.name.clone(),
                    c.domain.clone().unwrap_or_default(),
                    c.path.clone(),
                );
                (k, c)
            })
            .collect();

        for rec in captured {
            let domain = rec.domain.clone().unwrap_or_default();
            let key = (rec.name.clone(), domain.clone(), rec.path.clone());
            if domain.is_empty() {
                merged.retain(|k, _| k.0 != rec.name);
            } else {
                merged.remove(&(rec.name.clone(), String::new(), rec.path.clone()));
            }
            if expired_names.contains(&rec.name) {
                merged.remove(&key);
            } else {
                merged.insert(key, rec.clone());
            }
        }

        let updated: Vec<CookieRecord> = merged.into_values().collect();
        self.replace_cookie_records(&updated)?;
        Ok(true)
    }

    fn read_legacy_table_in_current_db(&self) -> LyraBooksResult<Vec<CookieRecord>> {
        let _guard = self.lock.lock();
        let conn = self.connect()?;
        let Ok(mut stmt) = conn.prepare("SELECT name, value FROM session_cookies") else {
            return Ok(Vec::new());
        };
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .filter(|(n, _)| !n.trim().is_empty())
            .map(|(n, v)| CookieRecord::new(n.trim(), v))
            .collect();
        Ok(rows)
    }
}

fn is_session_cookie_name(name: &str) -> bool {
    name == "orm-jwt" || name == "orm-rt"
}

fn is_sqlite_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("db" | "sqlite" | "sqlite3")
    )
}

fn read_legacy_sqlite(path: &Path) -> Vec<CookieRecord> {
    let Ok(conn) = Connection::open(path) else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare("SELECT name, value FROM session_cookies") else {
        return Vec::new();
    };
    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .ok()
        .map(|iter| {
            iter.filter_map(Result::ok)
                .filter(|(n, _)| !n.trim().is_empty())
                .map(|(n, v)| CookieRecord::new(n.trim(), v))
                .collect()
        })
        .unwrap_or_default()
}

fn read_legacy_json_file(path: &Path) -> Vec<CookieRecord> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let stripped = text.trim_start_matches('\u{FEFF}');
    normalize_cookie_records_payload(stripped).unwrap_or_default()
}

/// Normalize EditThisCookie JSON array, Cookie-Editor (`expirationDate`), wrapped `{"cookies": ...}`,
/// single cookie object, flat JSON dict, or `Cookie: a=1; b=2` header string into deduplicated `CookieRecord`s.
pub fn normalize_cookie_records_payload(raw: &str) -> LyraBooksResult<Vec<CookieRecord>> {
    let trimmed = raw.trim().trim_start_matches('\u{FEFF}');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let val: Value = serde_json::from_str(trimmed).map_err(|e| {
            LyraBooksError::new(
                ErrorCode::InvalidCookiesPayload,
                format!("Invalid cookie JSON: {e}"),
            )
        })?;
        return Ok(normalize_cookie_records_value(&val));
    }

    Ok(dedupe_cookie_records(cookies_from_cookie_header(trimmed)))
}

/// Normalize an already-parsed `serde_json::Value` into deduplicated `CookieRecord`s.
#[must_use]
pub fn normalize_cookie_records_value(val: &Value) -> Vec<CookieRecord> {
    let records = match val {
        Value::Object(map) => {
            if let Some(inner) = map.get("cookies") {
                match inner {
                    Value::Object(inner_map) => cookies_from_dict(inner_map),
                    Value::Array(arr) => cookies_from_list(arr),
                    Value::String(s) => cookies_from_cookie_header(s),
                    _ => Vec::new(),
                }
            } else if map.contains_key("name") && map.contains_key("value") {
                cookies_from_list(std::slice::from_ref(val))
            } else {
                cookies_from_dict(map)
            }
        }
        Value::Array(arr) => cookies_from_list(arr),
        Value::String(s) => cookies_from_cookie_header(s),
        _ => Vec::new(),
    };
    dedupe_cookie_records(records)
}

fn cookies_from_list(items: &[Value]) -> Vec<CookieRecord> {
    items
        .iter()
        .filter_map(|item| item.as_object())
        .filter_map(normalize_cookie_object)
        .collect()
}

fn cookies_from_dict(map: &serde_json::Map<String, Value>) -> Vec<CookieRecord> {
    let mut out = Vec::new();
    for (k, v) in map {
        let name = k.trim();
        if name.is_empty() {
            continue;
        }
        if let Some(obj) = v.as_object()
            && (obj.contains_key("name") || obj.contains_key("value"))
        {
            if let Some(rec) = normalize_cookie_object(obj) {
                out.push(rec);
            }
            continue;
        }
        if v.is_object() || v.is_array() {
            continue;
        }
        let val_str = scalar_to_string(v);
        out.push(CookieRecord::new(name, val_str));
    }
    out
}

fn cookies_from_cookie_header(raw: &str) -> Vec<CookieRecord> {
    let mut text = raw.trim();
    if text.len() >= 7 && text[..7].eq_ignore_ascii_case("cookie:") {
        text = text[7..].trim();
    }
    let mut out = Vec::new();
    for part in text.split(';') {
        let chunk = part.trim();
        let Some((name, value)) = chunk.split_once('=') else {
            continue;
        };
        let cookie_name = name.trim();
        if cookie_name.is_empty() {
            continue;
        }
        out.push(CookieRecord::new(cookie_name, value.trim()));
    }
    out
}

fn normalize_cookie_object(obj: &serde_json::Map<String, Value>) -> Option<CookieRecord> {
    let name = obj.get("name").map(scalar_to_string).unwrap_or_default();
    let name = name.trim().to_owned();
    if name.is_empty() {
        return None;
    }

    let value = obj.get("value").map(scalar_to_string).unwrap_or_default();
    let mut domain = obj
        .get("domain")
        .map(scalar_to_string)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if domain.starts_with('.') {
        domain = format!(".{}", domain.trim_start_matches('.'));
    }
    let path = obj
        .get("path")
        .map(scalar_to_string)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let path = if path.is_empty() {
        "/".to_owned()
    } else {
        path
    };

    let secure = obj.get("secure").and_then(Value::as_bool).unwrap_or(false);
    let http_only = obj
        .get("httpOnly")
        .or_else(|| obj.get("http_only"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let expires = obj
        .get("expires")
        .or_else(|| obj.get("expirationDate"))
        .and_then(parse_expires);
    let same_site = obj
        .get("sameSite")
        .or_else(|| obj.get("same_site"))
        .map(scalar_to_string)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    Some(CookieRecord {
        name,
        value,
        domain: if domain.is_empty() {
            None
        } else {
            Some(domain)
        },
        path,
        secure,
        http_only,
        expires,
        same_site,
    })
}

fn scalar_to_string(v: &Value) -> String {
    match v {
        Value::Null | Value::Object(_) | Value::Array(_) => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
    }
}

fn parse_expires(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<i64>()
                    .ok()
                    .or_else(|| t.parse::<f64>().ok().map(|f| f as i64))
            }
        }
        _ => None,
    }
}

fn dedupe_cookie_records(records: Vec<CookieRecord>) -> Vec<CookieRecord> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    for rec in records {
        let name = rec.name.trim().to_owned();
        if name.is_empty() {
            continue;
        }
        let domain_key = rec.domain.as_deref().unwrap_or("").to_ascii_lowercase();
        let path_key = if rec.path.is_empty() {
            "/".to_owned()
        } else {
            rec.path.clone()
        };
        let key = (name.clone(), domain_key, path_key.clone());
        if seen.insert(key) {
            out.push(CookieRecord {
                name,
                path: path_key,
                ..rec
            });
        }
    }
    out
}

fn now_unix_i64() -> i64 {
    Utc::now().timestamp()
}

fn now_unix_f64() -> f64 {
    Utc::now().timestamp_millis() as f64 / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockModeEncrypt;
    use tempfile::TempDir;

    type Aes128CbcEnc = cbc::Encryptor<Aes128>;

    fn make_session_settings(key: &str) -> SessionSettings {
        SessionSettings {
            encryption_key: Some(key.to_owned()),
            encryption_key_file: None,
            old_encryption_keys: Vec::new(),
        }
    }

    fn build_fernet_token(key: &[u8; 32], plaintext: &str) -> String {
        let signing_key = &key[..16];
        let enc_key: [u8; 16] = key[16..32].try_into().unwrap();
        let iv = [0x11u8; 16];
        let ts = 1_700_000_000u64.to_be_bytes();

        let pt_bytes = plaintext.as_bytes();
        let padded_len = ((pt_bytes.len() / 16) + 1) * 16;
        let mut buf = vec![0u8; padded_len];
        buf[..pt_bytes.len()].copy_from_slice(pt_bytes);
        let ct = Aes128CbcEnc::new(&enc_key.into(), &iv.into())
            .encrypt_padded::<Pkcs7>(&mut buf, pt_bytes.len())
            .unwrap();

        let mut body = Vec::new();
        body.push(FERNET_VERSION);
        body.extend_from_slice(&ts);
        body.extend_from_slice(&iv);
        body.extend_from_slice(ct);

        let mut mac = HmacSha256::new_from_slice(signing_key).unwrap();
        mac.update(&body);
        body.extend_from_slice(&mac.finalize().into_bytes());

        format!("{FERNET_PREFIX}{}", URL_SAFE.encode(body))
    }

    #[test]
    fn normalize_supports_all_cookie_formats() {
        // 1. EditThisCookie / Cookie-Editor array with expirationDate
        let arr = r#"[
            {"name":"orm-jwt","value":"jwt123","domain":".oreilly.com","path":"/","secure":true,"httpOnly":true,"expirationDate":2000000000.5,"sameSite":"lax"},
            {"name":"_abck","value":"ak123","domain":".oreilly.com"}
        ]"#;
        let recs = normalize_cookie_records_payload(arr).unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].expires, Some(2_000_000_000));
        assert!(recs[0].http_only);

        // 2. Wrapped object
        let wrapped = r#"{"cookies":{"orm-jwt":"a","orm-rt":"b"}}"#;
        assert_eq!(normalize_cookie_records_payload(wrapped).unwrap().len(), 2);

        // 3. Single cookie object
        let single = r#"{"name":"orm-jwt","value":"v1"}"#;
        assert_eq!(normalize_cookie_records_payload(single).unwrap().len(), 1);

        // 4. Flat dict
        let flat = r#"{"orm-jwt":"v1","orm-rt":"v2","ignored":{"bad":1}}"#;
        assert_eq!(normalize_cookie_records_payload(flat).unwrap().len(), 2);

        // 5. Cookie header
        let header = "Cookie: orm-jwt=abc=123; orm-rt=def";
        let h_recs = normalize_cookie_records_payload(header).unwrap();
        assert_eq!(h_recs.len(), 2);
        assert_eq!(h_recs[0].value, "abc=123");
    }

    #[test]
    fn aesgcm_roundtrip_fernet_migration_rotation_and_no_plaintext_in_db() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("session.sqlite3");
        let legacy_json = tmp.path().join("cookies.json");

        let raw_key_bytes = [0x42u8; 32];
        let key1 = URL_SAFE.encode(raw_key_bytes);
        let key2 = URL_SAFE.encode([0x99u8; 32]);

        let store =
            SessionStore::open(&db_path, &legacy_json, &make_session_settings(&key1)).unwrap();
        let count = store
            .save_payload(r#"[{"name":"orm-jwt","value":"super-secret-jwt","domain":".oreilly.com","expires":4102444800}]"#)
            .unwrap();
        assert_eq!(count, 1);

        // Verify raw SQLite column NEVER contains plaintext cookie value
        let conn = Connection::open(&db_path).unwrap();
        let stored_val: String = conn
            .query_row(
                "SELECT value FROM session_cookie_records WHERE name = 'orm-jwt'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(stored_val.starts_with(AESGCM_PREFIX));
        assert!(!stored_val.contains("super-secret-jwt"));

        // Inject a legacy Python Fernet row & a plaintext row, then open with rotated key2 (old=key1)
        let fernet_val = build_fernet_token(&raw_key_bytes, "legacy-rt-secret");
        conn.execute(
            "INSERT INTO session_cookie_records(name, value, domain, path, secure, http_only, expires, same_site, updated_at)
             VALUES ('orm-rt', ?1, '.oreilly.com', '/', 1, 1, 4102444800, NULL, 1.0)",
            [&fernet_val],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_cookie_records(name, value, domain, path, secure, http_only, expires, same_site, updated_at)
             VALUES ('plain_legacy', 'raw_plain_val', '.oreilly.com', '/', 0, 0, 4102444800, NULL, 1.0)",
            [],
        ).unwrap();
        drop(conn);

        let rotated_settings = SessionSettings {
            encryption_key: Some(key2),
            encryption_key_file: None,
            old_encryption_keys: vec![key1],
        };
        let store2 = SessionStore::open(&db_path, &legacy_json, &rotated_settings).unwrap();
        let loaded = store2.get_cookie_records().unwrap();
        assert_eq!(loaded.len(), 3);
        assert!(
            loaded
                .iter()
                .any(|c| c.name == "orm-rt" && c.value == "legacy-rt-secret")
        );
        assert!(
            loaded
                .iter()
                .any(|c| c.name == "plain_legacy" && c.value == "raw_plain_val")
        );

        // Confirm all rows are now re-encrypted to aesgcm:v1:
        let conn2 = Connection::open(&db_path).unwrap();
        let non_aes: i64 = conn2
            .query_row(
                "SELECT COUNT(*) FROM session_cookie_records WHERE value NOT LIKE 'aesgcm:v1:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(non_aes, 0);
    }

    #[test]
    fn merge_set_cookies_ignores_akamai_only_when_no_session_exists() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("session.sqlite3");
        let key = URL_SAFE_NO_PAD.encode([0x11u8; 32]);
        let store = SessionStore::open(
            &db_path,
            tmp.path().join("cookies.json"),
            &make_session_settings(&key),
        )
        .unwrap();

        let akamai = vec![CookieRecord::new("_abck", "bot-check")];
        assert!(!store.merge_set_cookies(&akamai).unwrap());
        assert!(!store.has_session_cookies().unwrap());
        assert!(store.get_cookie_records().unwrap().is_empty());

        // Once a session cookie exists, subsequent Set-Cookie updates persist
        store.save_payload(r#"{"orm-jwt": "jwt-token"}"#).unwrap();
        assert!(store.has_session_cookies().unwrap());
        assert!(store.merge_set_cookies(&akamai).unwrap());
        assert_eq!(store.get_cookie_records().unwrap().len(), 2);
    }

    #[test]
    fn migrates_legacy_cookies_json_and_removes_plaintext_file() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("session.sqlite3");
        let legacy_json = tmp.path().join("cookies.json");
        fs::write(&legacy_json, "\u{FEFF}{\"orm-jwt\": \"migrated-jwt\"}").unwrap();

        let key = URL_SAFE_NO_PAD.encode([0x22u8; 32]);
        let store =
            SessionStore::open(&db_path, &legacy_json, &make_session_settings(&key)).unwrap();
        let recs = store.load_cookie_records(true).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].value, "migrated-jwt");
        assert!(!legacy_json.exists());
    }

    #[test]
    fn filters_expired_and_orders_by_domain_specificity() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("session.sqlite3");
        let key = URL_SAFE_NO_PAD.encode([0x33u8; 32]);
        let store = SessionStore::open(
            &db_path,
            tmp.path().join("cookies.json"),
            &make_session_settings(&key),
        )
        .unwrap();

        store
            .replace_cookie_records(&[
                CookieRecord {
                    name: "expired".into(),
                    value: "old".into(),
                    domain: Some(".oreilly.com".into()),
                    path: "/".into(),
                    secure: true,
                    http_only: true,
                    expires: Some(1_000_000),
                    same_site: None,
                },
                CookieRecord {
                    name: "global".into(),
                    value: "g".into(),
                    domain: None,
                    path: "/".into(),
                    secure: false,
                    http_only: false,
                    expires: None,
                    same_site: None,
                },
                CookieRecord {
                    name: "root_dom".into(),
                    value: "r".into(),
                    domain: Some(".oreilly.com".into()),
                    path: "/".into(),
                    secure: false,
                    http_only: false,
                    expires: None,
                    same_site: None,
                },
                CookieRecord {
                    name: "sub_dom".into(),
                    value: "s".into(),
                    domain: Some("learning.oreilly.com".into()),
                    path: "/".into(),
                    secure: false,
                    http_only: false,
                    expires: None,
                    same_site: None,
                },
            ])
            .unwrap();

        let recs = store.get_cookie_records().unwrap();
        let names: Vec<&str> = recs.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["sub_dom", "root_dom", "global"]);
    }

    #[test]
    fn migrates_legacy_session_cookies_table_in_current_db() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("session.sqlite3");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE session_cookies (name TEXT NOT NULL, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_cookies (name, value) VALUES ('orm-rt', 'legacy-rt-val')",
            [],
        )
        .unwrap();
        drop(conn);

        let key = URL_SAFE_NO_PAD.encode([0x44u8; 32]);
        let store = SessionStore::open(
            &db_path,
            tmp.path().join("cookies.json"),
            &make_session_settings(&key),
        )
        .unwrap();
        let recs = store.load_cookie_records(true).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].name, "orm-rt");
        assert_eq!(recs[0].value, "legacy-rt-val");
    }
}
