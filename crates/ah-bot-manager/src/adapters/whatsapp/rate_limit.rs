// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp-Channel M3: per-install Cloud API rate-limit state +
//! delivery queue + sweeper helpers.
//!
//! Meta's Cloud API returns `429 Too Many Requests` once an install
//! crosses the documented per-app + per-phone-number throughput limit.
//! The response carries a `Retry-After` header (seconds OR HTTP-date)
//! the integration must honour before the next request lands.
//!
//! This module mirrors the GitHub-Channel M3 design in
//! [`adapters::github::concurrency::GitHubPauseState`]:
//!
//! 1. The Cloud API client (the real one — `RealWhatsAppApiClient`)
//!    surfaces a `WhatsAppError::RateLimited { resume_at }` whenever the
//!    response was a 429.  The webhook handler sees this error and
//!    records the install's pause-until via
//!    [`WhatsAppRateLimitState::pause_until`].
//!
//! 2. The next webhook delivery for the same install sees
//!    [`WhatsAppRateLimitState::is_paused`] return `true`; instead of
//!    dispatching, the handler enqueues the delivery via
//!    [`WhatsAppRateLimitState::enqueue`] and 200-responds to Meta so
//!    the platform does not retry.
//!
//! 3. A background sweeper task (spawned in `Server::with_state` —
//!    see `crate::whatsapp_inbound::spawn_rate_limit_sweeper` in the
//!    rest-server crate) ticks every 5 s.  For each install whose
//!    pause window has elapsed it drains the queue and re-dispatches
//!    each delivery through the normal dispatcher path.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use super::events::ParsedWhatsAppEvent;
use crate::ChatOrgInstall;

/// One delivery queued behind a paused install.  Stored as the parsed
/// event + install row so the sweeper can re-dispatch without
/// re-parsing the original webhook envelope (the dedup row has already
/// been recorded in `chat_webhook_deliveries`).
#[derive(Debug, Clone)]
pub struct QueuedWhatsAppDelivery {
    /// The install the delivery targeted.
    pub install: ChatOrgInstall,
    /// The parsed inbound event (one message — multi-message envelopes
    /// enqueue one entry per message).
    pub event: ParsedWhatsAppEvent,
}

/// Shared rate-limit + queue state for every WhatsApp install handled
/// by this AH server process.  Mutex-guarded HashMaps — the lookup is
/// one map access per inbound webhook so a single mutex per map is
/// fine in practice.
#[derive(Debug, Default)]
pub struct WhatsAppRateLimitState {
    paused_until: Mutex<HashMap<i64, i64>>,
    queue: Mutex<HashMap<i64, VecDeque<QueuedWhatsAppDelivery>>>,
}

impl WhatsAppRateLimitState {
    /// Construct an empty rate-limit state.
    pub fn new() -> Self {
        Self::default()
    }

    /// True when `install_id` is currently paused as of `now_unix_secs`.
    pub fn is_paused(&self, install_id: i64, now_unix_secs: i64) -> bool {
        let guard = self.paused_until.lock().expect("whatsapp rate-limit lock");
        guard.get(&install_id).map(|&until| now_unix_secs < until).unwrap_or(false)
    }

    /// Record that `install_id` is paused until `resume_at`
    /// (Unix-seconds).  Idempotent — if a later 429 reports a longer
    /// pause we adopt the longer deadline; an earlier deadline is
    /// ignored.
    pub fn pause_until(&self, install_id: i64, resume_at: i64) {
        let mut guard = self.paused_until.lock().expect("whatsapp rate-limit lock");
        let entry = guard.entry(install_id).or_insert(0);
        if resume_at > *entry {
            *entry = resume_at;
        }
    }

    /// Lookup the install's current pause deadline (`None` when not
    /// paused).  Public so tests can poll for pause-set.
    pub fn paused_until_value(&self, install_id: i64) -> Option<i64> {
        let guard = self.paused_until.lock().expect("whatsapp rate-limit lock");
        guard.get(&install_id).copied()
    }

    /// Queue a delivery to dispatch once the pause window expires.
    pub fn enqueue(&self, install_id: i64, delivery: QueuedWhatsAppDelivery) {
        let mut queues = self.queue.lock().expect("whatsapp rate-limit lock");
        queues.entry(install_id).or_default().push_back(delivery);
    }

    /// Drain queued deliveries for `install_id` ONLY when the pause
    /// window has elapsed (the sweeper's atomic ready-check).  Clears
    /// the pause record as a side-effect so subsequent webhooks
    /// dispatch normally.
    pub fn drain_ready(&self, install_id: i64, now: i64) -> Vec<QueuedWhatsAppDelivery> {
        // Cheap-out when the install isn't ready.
        {
            let paused = self.paused_until.lock().expect("whatsapp rate-limit lock");
            match paused.get(&install_id) {
                Some(&until) if now < until => return Vec::new(),
                _ => {}
            }
        }
        let drained = {
            let mut queues = self.queue.lock().expect("whatsapp rate-limit lock");
            queues
                .remove(&install_id)
                .map(|q| q.into_iter().collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let mut paused = self.paused_until.lock().expect("whatsapp rate-limit lock");
        paused.remove(&install_id);
        drained
    }

    /// Snapshot of the queue depth for `install_id` (test-only).
    pub fn queue_len(&self, install_id: i64) -> usize {
        let guard = self.queue.lock().expect("whatsapp rate-limit lock");
        guard.get(&install_id).map(|q| q.len()).unwrap_or(0)
    }

    /// Returns the set of installs whose pause window has expired as
    /// of `now_unix_secs`.  Used by the background sweeper.
    pub fn expired(&self, now_unix_secs: i64) -> Vec<i64> {
        let guard = self.paused_until.lock().expect("whatsapp rate-limit lock");
        guard
            .iter()
            .filter_map(|(id, until)| {
                if now_unix_secs >= *until {
                    Some(*id)
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Parse Meta's `Retry-After` header value into a wall-clock
/// resume-at timestamp.
///
/// Per RFC 7231, `Retry-After` MAY be either:
///   - a number of seconds (relative offset), or
///   - an HTTP-date.
///
/// Meta's Cloud API in practice always returns the seconds form, but
/// we accept either for robustness.  Returns `None` when the header
/// is missing or unparseable.
pub fn parse_retry_after(header: Option<&str>, now_unix_secs: i64) -> Option<i64> {
    let raw = header?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(secs) = raw.parse::<i64>() {
        // Floor at 1 s so the sweeper always has at least one tick.
        return Some(now_unix_secs + secs.max(1));
    }
    // HTTP-date.  `chrono::DateTime::parse_from_rfc2822` handles both
    // RFC1123 (the canonical form) and RFC1036.
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        let ts = dt.timestamp();
        if ts > now_unix_secs {
            return Some(ts);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_state_records_and_clears() {
        let state = WhatsAppRateLimitState::new();
        assert!(!state.is_paused(1, 100));
        state.pause_until(1, 200);
        assert!(state.is_paused(1, 100));
        assert!(!state.is_paused(1, 300));
        assert_eq!(state.paused_until_value(1), Some(200));
        // Later record raises the deadline; earlier is ignored.
        state.pause_until(1, 150);
        assert_eq!(state.paused_until_value(1), Some(200));
        state.pause_until(1, 500);
        assert_eq!(state.paused_until_value(1), Some(500));
    }

    #[test]
    fn drain_ready_returns_empty_while_paused() {
        let state = WhatsAppRateLimitState::new();
        state.pause_until(7, 500);
        let install = ChatOrgInstall {
            id: 7,
            channel_id: "c".into(),
            channel_type: "whatsapp".into(),
            platform_org_id: "p".into(),
            platform_base_url: None,
            access_token_enc: vec![],
            tenant_id: "t".into(),
            installed_by_ah_user_id: "u".into(),
            installed_at: "2026-01-01T00:00:00Z".into(),
            revoked_at: None,
            install_metadata: None,
            enterprise_id: None,
        };
        state.enqueue(
            7,
            QueuedWhatsAppDelivery {
                install: install.clone(),
                event: ParsedWhatsAppEvent {
                    business_account_id: "BA".into(),
                    phone_number_id: "PNI".into(),
                    sender_phone: "+1".into(),
                    sender_name: None,
                    wamid: "w1".into(),
                    timestamp: 1,
                    kind: super::super::events::WhatsAppMessageKind::Text,
                    text: Some("hi".into()),
                    media_id: None,
                    interactive_reply_id: None,
                    channel_type: crate::adapters::whatsapp::client::WHATSAPP_CHANNEL_TYPE,
                },
            },
        );
        assert_eq!(state.queue_len(7), 1);

        // Drain while paused — empty result.
        assert!(state.drain_ready(7, 100).is_empty());
        assert_eq!(state.queue_len(7), 1, "queue retained while paused");

        // After expiry — drain returns the entry and clears the pause.
        let drained = state.drain_ready(7, 600);
        assert_eq!(drained.len(), 1);
        assert_eq!(state.queue_len(7), 0);
        assert!(state.paused_until_value(7).is_none());
    }

    #[test]
    fn parse_retry_after_seconds_form() {
        assert_eq!(parse_retry_after(Some("2"), 100), Some(102));
        assert_eq!(parse_retry_after(Some("  5  "), 100), Some(105));
        // 0 floors to 1 second.
        assert_eq!(parse_retry_after(Some("0"), 100), Some(101));
        assert_eq!(parse_retry_after(Some(""), 100), None);
        assert_eq!(parse_retry_after(None, 100), None);
    }
}
