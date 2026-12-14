//! HMAC-SHA256 chained audit logging with automatic secret redaction and retention pruning.

use crate::config::{AuditSettings, ensure_secure_dir, set_mode_0600};
use crate::error::{ErrorCode, LyraBooksError, LyraBooksResult};
use crate::validators::sanitize_for_logs;
use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Sha256;
use std::collections::BTreeMap;
#[cfg(test)]
use std::fs;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "token",
    "secret",
    "key",
    "credential",
    "credentials",
    "auth",
    "api_key",
    "apikey",
    "private_key",
    "credit_card",
    "card_number",
    "access_token",
    "refresh_token",
    "session_token",
    "cookie",
    "cookies",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuditEventType {
    AuthLogin,
    AuthLogout,
    AuthFailed,
    AuthSessionCreated,
    AuthSessionExpired,
    AuthSessionRevoked,
    AccessDenied,
    AccessGranted,
    DataRead,
    DataWrite,
    DataDelete,
    DataExport,
    DataImport,
    ConfigChanged,
    SecretAccessed,
    SecretRotated,
    SystemStartup,
    SystemShutdown,
    ErrorValidation,
    ErrorSecurity,
    ErrorSsrfAttempt,
    DownloadStarted,
    DownloadCompleted,
    DownloadFailed,
    DownloadCancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditSeverity {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub entry_id: String,
    pub timestamp: String,
    pub event_type: AuditEventType,
    pub severity: AuditSeverity,
    pub request_id: Option<String>,
    pub user_id: Option<String>,
    pub source_ip: Option<String>,
    pub user_agent: Option<String>,
    pub action: String,
    pub resource: Option<String>,
    pub details: Value,
    pub prev_hash: String,
    pub integrity_hash: String,
}

impl AuditEntry {
    fn compute_hash(&self, key: &[u8]) -> LyraBooksResult<String> {
        let mut canonical = BTreeMap::new();
        canonical.insert("action", serde_json::to_value(&self.action)?);
        canonical.insert("details", canonicalize_json(&self.details));
        canonical.insert("entry_id", serde_json::to_value(&self.entry_id)?);
        canonical.insert("event_type", serde_json::to_value(self.event_type)?);
        canonical.insert("prev_hash", serde_json::to_value(&self.prev_hash)?);
        canonical.insert("request_id", serde_json::to_value(&self.request_id)?);
        canonical.insert("resource", serde_json::to_value(&self.resource)?);
        canonical.insert("severity", serde_json::to_value(self.severity)?);
        canonical.insert("source_ip", serde_json::to_value(&self.source_ip)?);
        canonical.insert("timestamp", serde_json::to_value(&self.timestamp)?);
        canonical.insert("user_agent", serde_json::to_value(&self.user_agent)?);
        canonical.insert("user_id", serde_json::to_value(&self.user_id)?);

        let payload = serde_json::to_vec(&canonical)?;
        let mut mac = HmacSha256::new_from_slice(key).map_err(|e| {
            LyraBooksError::new(ErrorCode::InternalError, format!("Invalid HMAC key: {e}"))
        })?;
        mac.update(&payload);
        Ok(hex_encode(&mac.finalize().into_bytes()))
    }
}

/// Thread-safe HMAC-chained audit logger.
pub struct AuditLogger {
    log_file: PathBuf,
    retention_days: u32,
    enabled: bool,
    fsync_enabled: bool,
    hmac_key: Vec<u8>,
    state: Mutex<AuditChainState>,
}

struct AuditChainState {
    last_hash: String,
    entry_count: usize,
}

impl std::fmt::Debug for AuditLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLogger")
            .field("log_file", &self.log_file)
            .field("enabled", &self.enabled)
            .field("retention_days", &self.retention_days)
            .finish()
    }
}

impl AuditLogger {
    /// Open or create an audit logger from `AuditSettings`.
    /// Verifies existing chain integrity and prunes expired entries on open.
    pub fn open(settings: &AuditSettings) -> LyraBooksResult<Self> {
        let key_str = settings.hmac_key.as_deref().ok_or_else(|| {
            LyraBooksError::new(ErrorCode::InternalError, "Audit HMAC key is required")
        })?;
        if key_str.len() < 64 {
            return Err(LyraBooksError::new(
                ErrorCode::InternalError,
                "Audit HMAC key must be at least 64 characters",
            ));
        }
        if let Some(parent) = settings.log_file.parent() {
            ensure_secure_dir(parent)?;
        }

        let logger = Self {
            log_file: settings.log_file.clone(),
            retention_days: settings.retention_days,
            enabled: settings.enabled,
            fsync_enabled: settings.fsync_enabled,
            hmac_key: key_str.as_bytes().to_vec(),
            state: Mutex::new(AuditChainState {
                last_hash: String::new(),
                entry_count: 0,
            }),
        };

        if logger.enabled {
            logger.prune_old_entries()?;
            logger.restore_and_verify()?;
            logger.log(
                AuditEventType::SystemStartup,
                AuditSeverity::Info,
                "audit_logger_initialized",
                None,
                None,
                None,
                None,
                None,
                Some(serde_json::json!({
                    "retention_days": logger.retention_days,
                    "pid": std::process::id(),
                })),
            )?;
        }

        Ok(logger)
    }

    /// Log an audit event, automatically redacting sensitive fields in `details`.
    #[allow(clippy::too_many_arguments)]
    pub fn log(
        &self,
        event_type: AuditEventType,
        severity: AuditSeverity,
        action: &str,
        request_id: Option<&str>,
        user_id: Option<&str>,
        source_ip: Option<&str>,
        user_agent: Option<&str>,
        resource: Option<&str>,
        details: Option<Value>,
    ) -> LyraBooksResult<Option<AuditEntry>> {
        if !self.enabled {
            return Ok(None);
        }

        let safe_details = sanitize_details(details.unwrap_or_else(|| Value::Object(Map::new())));
        let mut guard = self.state.lock();

        let mut entry = AuditEntry {
            entry_id: Uuid::new_v4().simple().to_string(),
            timestamp: Utc::now().to_rfc3339(),
            event_type,
            severity,
            request_id: request_id.map(|s| sanitize_for_logs(s, 100)),
            user_id: user_id.map(|s| sanitize_for_logs(s, 100)),
            source_ip: source_ip.map(|s| sanitize_for_logs(s, 64)),
            user_agent: user_agent.map(|s| sanitize_for_logs(s, 200)),
            action: sanitize_for_logs(action, 128),
            resource: resource.map(|s| sanitize_for_logs(s, 500)),
            details: safe_details,
            prev_hash: guard.last_hash.clone(),
            integrity_hash: String::new(),
        };
        entry.integrity_hash = entry.compute_hash(&self.hmac_key)?;

        let line = serde_json::to_string(&entry)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_file)?;
        writeln!(file, "{line}")?;
        file.flush()?;
        if self.fsync_enabled {
            file.sync_all()?;
        }
        set_mode_0600(&self.log_file)?;

        guard.last_hash = entry.integrity_hash.clone();
        guard.entry_count += 1;

        Ok(Some(entry))
    }

    /// Convenience helper for download lifecycle audit entries.
    pub fn log_download(
        &self,
        event_type: AuditEventType,
        book_id: &str,
        job_id: &str,
        success: bool,
        details: Option<Value>,
    ) -> LyraBooksResult<Option<AuditEntry>> {
        let severity = if event_type == AuditEventType::DownloadFailed {
            AuditSeverity::Error
        } else if success {
            AuditSeverity::Info
        } else {
            AuditSeverity::Warning
        };
        let mut map = match details {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        map.insert("book_id".to_owned(), Value::String(book_id.to_owned()));
        map.insert("job_id".to_owned(), Value::String(job_id.to_owned()));
        map.insert("success".to_owned(), Value::Bool(success));
        let action = match event_type {
            AuditEventType::DownloadStarted => "download_started",
            AuditEventType::DownloadCompleted => "download_completed",
            AuditEventType::DownloadFailed => "download_failed",
            AuditEventType::DownloadCancelled => "download_cancelled",
            _ => "download_event",
        };
        self.log(
            event_type,
            severity,
            action,
            None,
            None,
            None,
            None,
            Some(&format!("book:{book_id},job:{job_id}")),
            Some(Value::Object(map)),
        )
    }

    /// Verify the HMAC-SHA256 hash chain across every line of the audit log.
    pub fn verify_integrity(&self) -> LyraBooksResult<bool> {
        if !self.log_file.exists() {
            return Ok(true);
        }
        let file = File::open(&self.log_file)?;
        let reader = BufReader::new(file);
        let mut expected_prev = String::new();
        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry: AuditEntry = match serde_json::from_str(trimmed) {
                Ok(e) => e,
                Err(_) => return Ok(false),
            };
            if entry.prev_hash != expected_prev {
                return Ok(false);
            }
            let computed = entry.compute_hash(&self.hmac_key)?;
            if !constant_time_eq(computed.as_bytes(), entry.integrity_hash.as_bytes()) {
                return Ok(false);
            }
            expected_prev = entry.integrity_hash;
        }
        Ok(true)
    }

    #[must_use]
    pub fn log_file(&self) -> &Path {
        &self.log_file
    }

    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.state.lock().entry_count
    }

    fn restore_and_verify(&self) -> LyraBooksResult<()> {
        if !self.log_file.exists() {
            return Ok(());
        }
        let file = File::open(&self.log_file)?;
        let reader = BufReader::new(file);
        let mut expected_prev = String::new();
        let mut count = 0usize;

        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry: AuditEntry = serde_json::from_str(trimmed).map_err(|e| {
                LyraBooksError::new(
                    ErrorCode::InternalError,
                    format!("Audit log failed integrity verification (invalid JSON): {e}"),
                )
            })?;
            if entry.prev_hash != expected_prev {
                return Err(LyraBooksError::new(
                    ErrorCode::InternalError,
                    "Audit log failed integrity verification (broken chain)",
                ));
            }
            let computed = entry.compute_hash(&self.hmac_key)?;
            if !constant_time_eq(computed.as_bytes(), entry.integrity_hash.as_bytes()) {
                return Err(LyraBooksError::new(
                    ErrorCode::InternalError,
                    "Audit log failed integrity verification (HMAC mismatch)",
                ));
            }
            expected_prev = entry.integrity_hash;
            count += 1;
        }

        let mut guard = self.state.lock();
        guard.last_hash = expected_prev;
        guard.entry_count = count;
        Ok(())
    }

    /// Prune entries older than `retention_days` and re-chain remaining entries cleanly.
    pub fn prune_old_entries(&self) -> LyraBooksResult<usize> {
        if self.retention_days == 0 || !self.log_file.exists() {
            return Ok(0);
        }
        let mut state = self.state.lock();
        let Some(cutoff) = Duration::try_days(i64::from(self.retention_days))
            .and_then(|age| Utc::now().checked_sub_signed(age))
        else {
            return Ok(0);
        };
        let file = File::open(&self.log_file)?;
        let reader = BufReader::new(file);
        let mut kept: Vec<AuditEntry> = Vec::new();
        let mut total = 0usize;

        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            total += 1;
            let entry: AuditEntry = serde_json::from_str(trimmed).map_err(|e| {
                LyraBooksError::new(
                    ErrorCode::InternalError,
                    format!("Corrupt audit entry during retention pruning: {e}"),
                )
            })?;
            let keep = DateTime::parse_from_rfc3339(&entry.timestamp)
                .map(|ts| ts.with_timezone(&Utc) >= cutoff)
                .unwrap_or(true);
            if keep {
                kept.push(entry);
            }
        }

        let removed = total.saturating_sub(kept.len());
        if removed == 0 {
            return Ok(0);
        }

        // Re-chain surviving entries so chain integrity remains intact after pruning head entries.
        let mut prev_hash = String::new();
        let mut out_buf = String::new();
        for entry in &mut kept {
            entry.prev_hash = prev_hash.clone();
            entry.integrity_hash = entry.compute_hash(&self.hmac_key)?;
            prev_hash = entry.integrity_hash.clone();
            out_buf.push_str(&serde_json::to_string(entry)?);
            out_buf.push('\n');
        }
        crate::config::replace_file(&self.log_file, out_buf.as_bytes(), self.fsync_enabled)?;
        state.last_hash = prev_hash;
        state.entry_count = kept.len();
        Ok(removed)
    }
}

/// Redact sensitive keys recursively from audit JSON details.
#[must_use]
pub fn sanitize_details(val: Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if SENSITIVE_KEYS.contains(&lower.as_str()) {
                    out.insert(k, Value::String("[REDACTED]".to_owned()));
                } else {
                    out.insert(k, sanitize_details(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().take(100).map(sanitize_details).collect())
        }
        Value::String(s) => Value::String(sanitize_for_logs(&s, 1000)),
        other => other,
    }
}

fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_settings(dir: &Path) -> AuditSettings {
        AuditSettings {
            enabled: true,
            log_file: dir.join("audit.log"),
            retention_days: 365,
            fsync_enabled: false,
            hmac_key: Some("a".repeat(64)),
            hmac_key_file: None,
        }
    }

    #[test]
    fn redacts_sensitive_keys_and_verifies_hmac_chain() {
        let tmp = TempDir::new().unwrap();
        let settings = test_settings(tmp.path());
        let logger = AuditLogger::open(&settings).unwrap();

        logger
            .log(
                AuditEventType::AuthLogin,
                AuditSeverity::Info,
                "cookies_saved",
                None,
                None,
                None,
                None,
                Some("session"),
                Some(serde_json::json!({
                    "cookie": "secret-jwt-value",
                    "cookies": ["a", "b"],
                    "access_token": "tok-123",
                    "nested": {
                        "password": "hunter2",
                        "count": 3
                    }
                })),
            )
            .unwrap();

        assert!(logger.verify_integrity().unwrap());
        let raw = fs::read_to_string(settings.log_file.clone()).unwrap();
        assert!(!raw.contains("secret-jwt-value"));
        assert!(!raw.contains("tok-123"));
        assert!(!raw.contains("hunter2"));
        assert!(raw.contains("[REDACTED]"));

        // Tampering breaks verification
        let tampered = raw.replace("cookies_saved", "cookies_hacked");
        fs::write(&settings.log_file, tampered).unwrap();
        assert!(!logger.verify_integrity().unwrap());
    }

    #[test]
    fn prunes_expired_entries_and_preserves_chain() {
        let tmp = TempDir::new().unwrap();
        let mut settings = test_settings(tmp.path());
        settings.retention_days = 7;

        let logger = AuditLogger::open(&settings).unwrap();
        logger
            .log(
                AuditEventType::DataWrite,
                AuditSeverity::Info,
                "recent_event",
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();

        // Inject an old entry at the beginning and re-chain
        let lines: Vec<AuditEntry> = fs::read_to_string(&settings.log_file)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let mut old_entry = lines[0].clone();
        old_entry.action = "expired_legacy_action".to_owned();
        old_entry.timestamp = (Utc::now() - Duration::days(30)).to_rfc3339();
        old_entry.prev_hash = String::new();
        old_entry.integrity_hash = old_entry.compute_hash(&logger.hmac_key).unwrap();

        let mut all = vec![old_entry];
        let mut prev = all[0].integrity_hash.clone();
        for mut e in lines {
            e.prev_hash = prev.clone();
            e.integrity_hash = e.compute_hash(&logger.hmac_key).unwrap();
            prev = e.integrity_hash.clone();
            all.push(e);
        }
        let body = all
            .iter()
            .map(|e| serde_json::to_string(e).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(&settings.log_file, body).unwrap();

        let logger2 = AuditLogger::open(&settings).unwrap();
        assert!(logger2.verify_integrity().unwrap());
        let final_content = fs::read_to_string(&settings.log_file).unwrap();
        assert!(final_content.contains("recent_event"));
        assert!(!final_content.contains("expired_legacy_action"));
    }

    #[test]
    fn live_retention_resets_the_count_and_next_entry() {
        let tmp = TempDir::new().unwrap();
        let settings = test_settings(tmp.path());
        let logger = AuditLogger::open(&settings).unwrap();
        let mut entry: AuditEntry =
            serde_json::from_str(&fs::read_to_string(&settings.log_file).unwrap()).unwrap();
        entry.timestamp = (Utc::now() - Duration::days(400)).to_rfc3339();
        entry.integrity_hash = entry.compute_hash(&logger.hmac_key).unwrap();
        fs::write(
            &settings.log_file,
            serde_json::to_string(&entry).unwrap() + "\n",
        )
        .unwrap();
        assert_eq!(logger.prune_old_entries().unwrap(), 1);
        assert_eq!(logger.entry_count(), 0);
        logger
            .log(
                AuditEventType::DataWrite,
                AuditSeverity::Info,
                "new",
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(logger.entry_count(), 1);
        assert!(logger.verify_integrity().unwrap());
    }

    #[test]
    fn retention_longer_than_the_calendar_keeps_the_log() {
        let tmp = TempDir::new().unwrap();
        let mut settings = test_settings(tmp.path());
        settings.retention_days = u32::MAX;
        let logger = AuditLogger::open(&settings).unwrap();
        assert_eq!(logger.prune_old_entries().unwrap(), 0);
        assert!(logger.verify_integrity().unwrap());
    }
}
