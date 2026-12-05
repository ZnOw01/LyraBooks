//! O'Reilly authentication service: JWT pre-check, `/profile/` probe,
//! and transactional cookie save with rollback on invalid session.

use crate::http_client::OreillyHttpClient;
use crate::transport::TransportResponse;
use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use chrono::{DateTime, SecondsFormat, Utc};
use lyrabooks_core::{AuthStatus, ErrorCode, LyraBooksError, LyraBooksResult};
use serde_json::Value;
use std::sync::Arc;

/// Authentication service backed by [`OreillyHttpClient`] and its [`SessionStore`].
#[derive(Debug, Clone)]
pub struct AuthService {
    http: Arc<OreillyHttpClient>,
}

impl AuthService {
    #[must_use]
    pub fn new(http: Arc<OreillyHttpClient>) -> Self {
        Self { http }
    }

    /// Decode and validate the `orm-jwt` cookie's `exp` claim (`exp > now + 60`).
    /// Returns `None` if no `orm-jwt` cookie is stored.
    #[must_use]
    pub fn jwt_status(&self) -> Option<AuthStatus> {
        let token = self.http.cookie_value("orm-jwt")?;
        Some(evaluate_jwt_token(&token, Utc::now().timestamp()))
    }

    /// Check current session status.
    ///
    /// - If `orm-jwt` is valid (`exp > now + 60`), returns `valid: true`.
    /// - If `orm-jwt` is expired/invalid and `orm-rt` is absent, returns
    ///   `AuthStatus { valid: false, reason: Some("not_authenticated"), ... }`.
    /// - Otherwise probes `GET /profile/` without following redirects.
    pub async fn get_status(&self) -> LyraBooksResult<AuthStatus> {
        if let Some(jwt) = self.jwt_status() {
            if jwt.valid {
                return Ok(jwt);
            }
            if !self.http.has_refresh_cookie() {
                return Ok(AuthStatus {
                    valid: false,
                    reason: Some("not_authenticated".to_owned()),
                    expires_at: jwt.expires_at,
                });
            }
            return self.probe_profile(jwt.expires_at).await;
        }
        self.probe_profile(None).await
    }

    /// Unconditionally probe `GET /profile/` without redirects to verify the live session.
    pub async fn verify_profile(&self) -> LyraBooksResult<AuthStatus> {
        let expires_at = self.jwt_status().and_then(|s| s.expires_at);
        self.probe_profile(expires_at).await
    }

    /// Save raw cookies payload, verify against `/profile/`, and roll back the previous
    /// session cookies if verification fails.
    pub async fn save_and_verify_cookies(&self, payload: &str) -> LyraBooksResult<AuthStatus> {
        let store = self.http.session_store();
        let snapshot = store.get_cookie_records()?;

        // Validate and persist new cookies (save_payload validates before mutating SQLite).
        store.save_payload(payload)?;
        if let Err(err) = self.http.reload_cookies() {
            let _ = store.replace_cookie_records(&snapshot);
            let _ = self.http.reload_cookies();
            return Err(err);
        }

        if !self.http.has_session_cookie() {
            let _ = store.replace_cookie_records(&snapshot);
            let _ = self.http.reload_cookies();
            return Err(LyraBooksError::new(
                ErrorCode::InvalidSessionAfterCookies,
                "Saved cookies do not contain an active O'Reilly session (orm-jwt or orm-rt)",
            ));
        }

        let jwt = self.jwt_status();
        if let Some(ref status) = jwt
            && !status.valid
            && !self.http.has_refresh_cookie()
        {
            let _ = store.replace_cookie_records(&snapshot);
            let _ = self.http.reload_cookies();
            return Err(LyraBooksError::new(
                ErrorCode::InvalidSessionAfterCookies,
                "Saved session token is expired and no refresh cookie is present",
            ));
        }

        let expires_at = jwt.and_then(|s| s.expires_at);
        match self.probe_profile(expires_at).await {
            Ok(status) if status.valid => Ok(status),
            Ok(status) => {
                let _ = store.replace_cookie_records(&snapshot);
                let _ = self.http.reload_cookies();
                let reason = status.reason.as_deref().unwrap_or("not_authenticated");
                Err(LyraBooksError::new(
                    ErrorCode::InvalidSessionAfterCookies,
                    format!("Saved cookies failed session verification ({reason})"),
                )
                .with_details(serde_json::json!({ "reason": reason })))
            }
            Err(err) => {
                let _ = store.replace_cookie_records(&snapshot);
                let _ = self.http.reload_cookies();
                Err(LyraBooksError::new(
                    ErrorCode::InvalidSessionAfterCookies,
                    format!("Session verification request failed: {}", err.message),
                ))
            }
        }
    }

    async fn probe_profile(&self, expires_at: Option<String>) -> LyraBooksResult<AuthStatus> {
        let resp = self.http.get("/profile/", false).await?;
        Ok(parse_profile_response(&resp, expires_at))
    }
}

/// Evaluate a JWT string against `now_unix` (`exp > now_unix + 60`).
#[must_use]
pub fn evaluate_jwt_token(token: &str, now_unix: i64) -> AuthStatus {
    let Some(payload) = decode_jwt_payload(token) else {
        return AuthStatus {
            valid: false,
            reason: Some("invalid_token".to_owned()),
            expires_at: None,
        };
    };

    let exp = payload
        .get("exp")
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);

    let expires_at = DateTime::<Utc>::from_timestamp(exp, 0)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true));

    if exp <= now_unix.saturating_add(60) {
        return AuthStatus {
            valid: false,
            reason: Some("token_expired".to_owned()),
            expires_at,
        };
    }

    AuthStatus {
        valid: true,
        reason: None,
        expires_at,
    }
}

fn decode_jwt_payload(token: &str) -> Option<Value> {
    let payload_b64 = token.split('.').nth(1)?;
    let trimmed = payload_b64.trim();
    if trimmed.is_empty() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(trimmed.trim_end_matches('='))
        .or_else(|_| URL_SAFE.decode(trimmed))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

/// Interpret `/profile/` response without redirects into an [`AuthStatus`].
#[must_use]
pub fn parse_profile_response(resp: &TransportResponse, expires_at: Option<String>) -> AuthStatus {
    let url_lower = resp.url.to_ascii_lowercase();
    if url_lower.contains("login") || url_lower.contains("signin") {
        return AuthStatus {
            valid: false,
            reason: Some("not_authenticated".to_owned()),
            expires_at,
        };
    }

    if let Some(loc) = resp.header("location") {
        let loc_lower = loc.to_ascii_lowercase();
        if loc_lower.contains("login") || loc_lower.contains("signin") {
            return AuthStatus {
                valid: false,
                reason: Some("not_authenticated".to_owned()),
                expires_at,
            };
        }
    }

    if resp.status != 200 {
        return AuthStatus {
            valid: false,
            reason: Some("not_authenticated".to_owned()),
            expires_at,
        };
    }

    if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&resp.body) {
        if map.get("user_type").and_then(Value::as_str) == Some("Expired") {
            return AuthStatus {
                valid: false,
                reason: Some("subscription_expired".to_owned()),
                expires_at,
            };
        }
        return AuthStatus {
            valid: true,
            reason: None,
            expires_at,
        };
    }

    let text = resp.text();
    let text_lower = text.to_ascii_lowercase();

    if text.contains(r#""user_type":"Expired""#) || text.contains(r#""user_type": "Expired""#) {
        return AuthStatus {
            valid: false,
            reason: Some("subscription_expired".to_owned()),
            expires_at,
        };
    }

    if text_lower.contains("<html") || text_lower.contains("<!doctype html") {
        if text_lower.contains("login") || text_lower.contains("signin") {
            return AuthStatus {
                valid: false,
                reason: Some("not_authenticated".to_owned()),
                expires_at,
            };
        }
        return AuthStatus {
            valid: true,
            reason: None,
            expires_at,
        };
    }

    AuthStatus {
        valid: false,
        reason: Some("not_authenticated".to_owned()),
        expires_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn make_jwt(exp: i64) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"sub":"user","exp":{exp}}}"#));
        format!("{header}.{payload}.sig")
    }

    #[test]
    fn jwt_exp_check_enforces_60s_leeway() {
        let now = 1_700_000_000;
        let valid_tok = make_jwt(now + 120);
        let valid_status = evaluate_jwt_token(&valid_tok, now);
        assert!(valid_status.valid);
        assert!(valid_status.reason.is_none());

        let borderline_tok = make_jwt(now + 60);
        let borderline_status = evaluate_jwt_token(&borderline_tok, now);
        assert!(!borderline_status.valid);
        assert_eq!(borderline_status.reason.as_deref(), Some("token_expired"));

        let bad_tok = "not.a.jwt";
        let bad_status = evaluate_jwt_token(bad_tok, now);
        assert!(!bad_status.valid);
        assert_eq!(bad_status.reason.as_deref(), Some("invalid_token"));
    }

    #[test]
    fn profile_response_classification() {
        let ok_json = TransportResponse {
            status: 200,
            url: "https://learning.oreilly.com/profile/".into(),
            headers: vec![],
            body: Bytes::from_static(br#"{"user_type":"Enterprise"}"#),
        };
        assert!(parse_profile_response(&ok_json, None).valid);

        let expired_json = TransportResponse {
            status: 200,
            url: "https://learning.oreilly.com/profile/".into(),
            headers: vec![],
            body: Bytes::from_static(br#"{"user_type":"Expired"}"#),
        };
        let s = parse_profile_response(&expired_json, None);
        assert!(!s.valid);
        assert_eq!(s.reason.as_deref(), Some("subscription_expired"));

        let login_html = TransportResponse {
            status: 200,
            url: "https://learning.oreilly.com/profile/".into(),
            headers: vec![],
            body: Bytes::from_static(b"<html><body>Please SignIn</body></html>"),
        };
        let s2 = parse_profile_response(&login_html, None);
        assert!(!s2.valid);
        assert_eq!(s2.reason.as_deref(), Some("not_authenticated"));

        let redirect_302 = TransportResponse {
            status: 302,
            url: "https://learning.oreilly.com/profile/".into(),
            headers: vec![("Location".into(), "/accounts/login/".into())],
            body: Bytes::new(),
        };
        let s3 = parse_profile_response(&redirect_302, None);
        assert!(!s3.valid);
        assert_eq!(s3.reason.as_deref(), Some("not_authenticated"));
    }
}
