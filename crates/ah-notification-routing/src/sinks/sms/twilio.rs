// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reference [`SmsProvider`] implementation that talks to Twilio's REST
//! API.
//!
//! ## How it works
//!
//! Calls `POST https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Messages.json`
//! with HTTP Basic Auth (`account_sid:auth_token`).  The form-encoded
//! body carries `From`, `To`, and `Body`.  On success Twilio returns a
//! JSON object whose `sid` field is the message SID — that's the
//! `provider_message_id` we surface in [`SmsReceipt`].
//!
//! ## Tests
//!
//! Integration tests do NOT exercise the real Twilio endpoint.  The
//! reference impl is here so production deployments have a starting
//! point; CI uses [`TestSmsProvider`](super::test_provider::TestSmsProvider).
//!
//! [`SmsReceipt`]: super::SmsReceipt

use super::{SmsProvider, SmsProviderError, SmsReceipt};
use async_trait::async_trait;
use base64::Engine;
use chrono::Utc;
use std::time::Duration;

/// Twilio REST API base — the SID is appended to form the per-account
/// `Messages.json` URL.
const TWILIO_BASE: &str = "https://api.twilio.com/2010-04-01/Accounts";

/// Provider id surfaced via [`SmsProvider::id`].  Operators that wire
/// multiple Twilio accounts (e.g. dev + prod) should construct
/// [`TwilioProvider`] with distinct `provider_id` values for clarity.
pub const TWILIO_PROVIDER_ID: &str = "twilio";

/// Production Twilio provider.
pub struct TwilioProvider {
    account_sid: String,
    auth_token: String,
    from_number: String,
    provider_id: String,
    client: reqwest::Client,
    timeout: Duration,
}

impl TwilioProvider {
    /// Build a provider from explicit credentials.
    pub fn new(
        account_sid: impl Into<String>,
        auth_token: impl Into<String>,
        from_number: impl Into<String>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            account_sid: account_sid.into(),
            auth_token: auth_token.into(),
            from_number: from_number.into(),
            provider_id: TWILIO_PROVIDER_ID.to_string(),
            client,
            timeout: Duration::from_secs(30),
        }
    }

    /// Override the provider id (when multiple Twilio accounts coexist).
    pub fn with_provider_id(mut self, id: impl Into<String>) -> Self {
        self.provider_id = id.into();
        self
    }

    /// Override the per-request timeout (default 30s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Try to build a provider from environment variables:
    ///   * `TWILIO_ACCOUNT_SID`
    ///   * `TWILIO_AUTH_TOKEN`
    ///   * `TWILIO_FROM_NUMBER`
    ///
    /// Returns `None` when any of the three is missing.  Used by the
    /// rest-server dependency wiring to register a Twilio-backed SMS
    /// sink at boot when credentials are present, or skip it otherwise.
    pub fn from_env() -> Option<Self> {
        let account_sid = std::env::var("TWILIO_ACCOUNT_SID").ok()?;
        let auth_token = ah_proc_contain::server_secrets::var("TWILIO_AUTH_TOKEN").ok()?;
        let from_number = std::env::var("TWILIO_FROM_NUMBER").ok()?;
        Some(Self::new(account_sid, auth_token, from_number))
    }
}

#[async_trait]
impl SmsProvider for TwilioProvider {
    fn id(&self) -> &str {
        &self.provider_id
    }

    async fn send_sms(&self, to: &str, body: &str) -> Result<SmsReceipt, SmsProviderError> {
        let url = format!("{TWILIO_BASE}/{}/Messages.json", self.account_sid);
        let basic = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", self.account_sid, self.auth_token));

        let params = [
            ("From", self.from_number.as_str()),
            ("To", to),
            ("Body", body),
        ];

        let resp = self
            .client
            .post(&url)
            .header("Authorization", format!("Basic {basic}"))
            .header("Accept", "application/json")
            .form(&params)
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| SmsProviderError::Transient(format!("twilio POST: {e}")))?;

        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| SmsProviderError::Transient(format!("twilio read response body: {e}")))?;

        if status.is_success() {
            // Twilio's success body is JSON with a `sid` field.
            let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
                SmsProviderError::Internal(format!("twilio response not JSON: {e}"))
            })?;
            let sid = v
                .get("sid")
                .and_then(|s| s.as_str())
                .ok_or_else(|| SmsProviderError::Internal("twilio: missing `sid`".to_string()))?
                .to_string();
            return Ok(SmsReceipt {
                provider_message_id: sid,
                sent_at: Utc::now(),
            });
        }

        let body_str = String::from_utf8_lossy(&bytes).into_owned();
        // 5xx — transient.  4xx (especially 400 = bad number, 401 = bad
        // creds) — permanent.
        if status.is_server_error() {
            return Err(SmsProviderError::Transient(format!(
                "twilio {status}: {body_str}"
            )));
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(SmsProviderError::Unavailable(format!(
                "twilio {status}: {body_str}"
            )));
        }
        Err(SmsProviderError::Rejected(format!(
            "twilio {status}: {body_str}"
        )))
    }

    async fn is_available(&self) -> bool {
        // We don't do an account-status pre-flight: it'd cost a real
        // API request on every route eval.  Treat as healthy unless a
        // send fails with Unavailable.
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_id_defaults_to_twilio() {
        let p = TwilioProvider::new("AC123", "tok", "+15555550100");
        assert_eq!(p.id(), TWILIO_PROVIDER_ID);
    }

    #[test]
    fn provider_id_can_be_overridden() {
        let p = TwilioProvider::new("AC123", "tok", "+15555550100").with_provider_id("twilio-prod");
        assert_eq!(p.id(), "twilio-prod");
    }

    #[test]
    fn from_env_returns_none_when_creds_missing() {
        // Snapshot + clear the env vars to keep the test deterministic.
        let prev_sid = std::env::var("TWILIO_ACCOUNT_SID").ok();
        let prev_tok = std::env::var("TWILIO_AUTH_TOKEN").ok();
        let prev_from = std::env::var("TWILIO_FROM_NUMBER").ok();
        // SAFETY: tests run single-threaded for env-var manipulation;
        // we restore at the end.
        unsafe {
            std::env::remove_var("TWILIO_ACCOUNT_SID");
            std::env::remove_var("TWILIO_AUTH_TOKEN");
            std::env::remove_var("TWILIO_FROM_NUMBER");
        }
        assert!(TwilioProvider::from_env().is_none());
        unsafe {
            if let Some(v) = prev_sid {
                std::env::set_var("TWILIO_ACCOUNT_SID", v);
            }
            if let Some(v) = prev_tok {
                std::env::set_var("TWILIO_AUTH_TOKEN", v);
            }
            if let Some(v) = prev_from {
                std::env::set_var("TWILIO_FROM_NUMBER", v);
            }
        }
    }
}
