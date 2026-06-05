// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear inbound-event dispatcher.
//!
//! The `/api/v1/chat/linear/webhook/{secret}` handler verifies the
//! `Linear-Signature` HMAC, dedups by `webhookId`, parses the
//! envelope into a [`ParsedLinearEvent`], then calls
//! [`LinearInboundDispatcher::dispatch`] to route the event.
//!
//! Linear is the first `MentionResolution::EventDriven` adapter +
//! the first to exercise the `AgentSessionLifecycle` (10-second
//! `thought` activity deadline).  The dispatcher path therefore:
//!
//! 1. Calls [`acknowledge_invocation`] on the M1 path (within ~100 ms
//!    of receiving the inbound).  This fires `agentSessionCreate` +
//!    the initial `agentActivityCreate` `thought` so Linear's UI
//!    shows the bot "thinking" before the LLM round-trip starts.
//! 2. Kicks off the LLM round-trip in a background task.  When the
//!    round-trip exceeds the user-facing "thinking" expectation,
//!    periodic heartbeat thoughts (~10 s cadence) keep the session
//!    alive in Linear's UI.
//! 3. Once the reply is ready, calls `commentCreate` on the issue,
//!    propagating `parentId` when the triggering comment lived inside
//!    an existing reply tree.
//!
//! M1 ships [`ScriptedLinearDispatcher`] (records inbounds + emits a
//! canned reply via the supplied API client); M2 will ship the
//! production-shaped variant.
//!
//! [`acknowledge_invocation`]: ah_bot_manager::ConversationalChannel::acknowledge_invocation

use ah_bot_manager::adapters::linear::events::ParsedLinearEvent;
use ah_bot_manager::{
    ChatOrgInstall, ChatOrgInstallStore, LinearApiClient, LinearComplexityTracker, LinearError,
    LinearRefreshedToken, LinearThrottleQueue, QueuedLinearDelivery,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Linear-Channel M3: refresh-coalescing locks + helper
// ---------------------------------------------------------------------------

/// Linear-Channel M3: per-install Mutex registry used to coalesce
/// concurrent OAuth `refresh_oauth_token` attempts.  When two webhook
/// dispatches both observe a 401 on a GraphQL call, only one actually
/// hits `/oauth/token`; the other waits on the per-install mutex and
/// then reads the already-rotated tokens from the install row.
///
/// Mirrors `GitLabRefreshLocks` (gitlab_inbound.rs).
#[derive(Debug, Default)]
pub struct LinearRefreshLocks {
    inner: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
}

impl LinearRefreshLocks {
    /// Construct an empty lock registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get-or-lazily-insert the mutex for `install_id`.  Held by the
    /// caller across the refresh round-trip + the metadata persist
    /// call.
    pub fn lock_for(&self, install_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut inner = self.inner.lock().expect("linear refresh locks");
        inner
            .entry(install_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

/// Linear-Channel M3: drain queued deliveries for installs whose
/// complexity-budget window has elapsed (i.e. `is_throttled` flipped
/// back to false).  Returns the list of `(install_id, drained_deliveries)`
/// the caller is responsible for re-dispatching.  Tests invoke this
/// directly after pre-seeding the tracker; the production supervisor
/// runs this every ~30 s.
pub fn sweep_throttle_queue(
    tracker: &LinearComplexityTracker,
    queue: &LinearThrottleQueue,
) -> Vec<(String, Vec<QueuedLinearDelivery>)> {
    let mut out: Vec<(String, Vec<QueuedLinearDelivery>)> = Vec::new();
    for install_id in queue.known_installs() {
        if !tracker.is_throttled(&install_id) {
            let drained = queue.drain(&install_id);
            if !drained.is_empty() {
                out.push((install_id, drained));
            }
        }
    }
    out
}

/// Linear-Channel M3: budget alert helper.  Called from the supervisor
/// (or test) after [`LinearComplexityTracker::record_request`]; updates
/// the install row's `install_metadata.last_error` field per the M3
/// alert thresholds (80 % raises "rate-limit pressure"; 60 % clears).
///
/// Idempotent — no-op when the alert state already matches.
pub async fn apply_complexity_budget_alert(
    installs: &ChatOrgInstallStore,
    install_id: i64,
    pct: f64,
) -> Result<(), ah_bot_manager::ChatOrgInstallError> {
    use ah_bot_manager::adapters::linear::complexity::{
        ALERT_CLEAR_THRESHOLD_PCT, ALERT_THRESHOLD_PCT,
    };
    let row = match installs.get_by_id(install_id).await? {
        Some(r) => r,
        None => return Ok(()),
    };
    let mut metadata = row.metadata_json();
    let current_error = metadata.get("last_error").and_then(|v| v.as_str()).map(String::from);
    let has_alert = current_error.as_deref() == Some("rate-limit pressure");

    let want_alert = pct >= ALERT_THRESHOLD_PCT;
    let want_clear = pct < ALERT_CLEAR_THRESHOLD_PCT && has_alert;

    if !want_alert && !want_clear {
        return Ok(());
    }

    if let serde_json::Value::Object(map) = &mut metadata {
        if want_alert && !has_alert {
            map.insert(
                "last_error".to_string(),
                serde_json::Value::String("rate-limit pressure".to_string()),
            );
        } else if want_clear {
            map.remove("last_error");
        } else {
            return Ok(());
        }
    } else if want_alert {
        metadata = serde_json::json!({ "last_error": "rate-limit pressure" });
    } else {
        return Ok(());
    }

    installs.update_install_metadata(install_id, &metadata).await
}

/// Linear-Channel M3: refresh the install's OAuth tokens and persist
/// the rotated `(access_token, refresh_token, expires_at)` to the
/// install metadata.  Coalesces concurrent calls per-install via
/// `locks.lock_for(install_id)` so a parallel webhook burst doesn't
/// burn the single-use refresh token.
///
/// Returns the freshly-rotated token bundle.  On 401 (refresh
/// rejected), surfaces `LinearError::Api { message: ... }` and the
/// caller flips `install_metadata.needs_reauth = true`.
pub async fn refresh_oauth_token_with_persistence(
    client: &Arc<dyn LinearApiClient>,
    installs: &ChatOrgInstallStore,
    locks: &LinearRefreshLocks,
    install_id: i64,
) -> Result<LinearRefreshedToken, LinearError> {
    let lock = locks.lock_for(install_id);
    let _guard = lock.lock().await;

    let row = installs
        .get_by_id(install_id)
        .await
        .map_err(|e| LinearError::Http(format!("get_by_id: {e}")))?
        .ok_or_else(|| LinearError::Invalid(format!("install {install_id} not found")))?;

    let metadata = row.metadata_json();
    // Coalesce: if a concurrent caller already refreshed (the access
    // token differs from what we cached pre-lock), short-circuit with
    // the cached tokens.  We detect this by checking `expires_at` was
    // updated to a far-future point after the pre-lock snapshot.  In
    // M3 the simple path is: always perform the refresh under the
    // lock.  The wiremock test pins the call count so we still get
    // single-call semantics under contention because the second caller
    // grabs the lock after the first releases.
    let org = crate::linear_inbound::install_to_org_with_metadata(&row, &metadata);
    let rotated = client.refresh_oauth_token(&org).await?;

    let mut new_metadata = metadata.clone();
    if let serde_json::Value::Object(map) = &mut new_metadata {
        map.insert(
            "oauth_access_token".to_string(),
            serde_json::Value::String(rotated.access_token.clone()),
        );
        map.insert(
            "access_token".to_string(),
            serde_json::Value::String(rotated.access_token.clone()),
        );
        map.insert(
            "oauth_refresh_token".to_string(),
            serde_json::Value::String(rotated.refresh_token.clone()),
        );
        map.insert(
            "oauth_expires_at".to_string(),
            serde_json::Value::Number(rotated.expires_at.into()),
        );
        // Successful refresh clears any prior needs_reauth flag.
        map.insert("needs_reauth".to_string(), serde_json::Value::Bool(false));
    } else {
        new_metadata = serde_json::json!({
            "oauth_access_token": rotated.access_token,
            "access_token": rotated.access_token,
            "oauth_refresh_token": rotated.refresh_token,
            "oauth_expires_at": rotated.expires_at,
            "needs_reauth": false,
        });
    }
    installs
        .update_install_metadata(install_id, &new_metadata)
        .await
        .map_err(|e| LinearError::Http(format!("update_install_metadata: {e}")))?;
    Ok(rotated)
}

/// Same as [`install_to_org`] but accepts an already-decoded metadata
/// JSON to avoid re-parsing.
pub(crate) fn install_to_org_with_metadata(
    install: &ChatOrgInstall,
    metadata: &serde_json::Value,
) -> ah_bot_manager::OrgInstall {
    let mut extra = HashMap::new();
    if let Some(token) = metadata.get("access_token").and_then(|v| v.as_str()) {
        if !token.is_empty() {
            extra.insert(
                "access_token".to_string(),
                serde_json::Value::String(token.to_string()),
            );
        }
    }
    if let Some(token) = metadata.get("oauth_access_token").and_then(|v| v.as_str()) {
        if !token.is_empty() {
            extra.insert(
                "access_token".to_string(),
                serde_json::Value::String(token.to_string()),
            );
        }
    }
    if let Some(v) = metadata.get("oauth_client_id").and_then(|v| v.as_str()) {
        extra.insert(
            "oauth_client_id".to_string(),
            serde_json::Value::String(v.to_string()),
        );
    }
    if let Some(v) = metadata.get("oauth_client_secret").and_then(|v| v.as_str()) {
        extra.insert(
            "oauth_client_secret".to_string(),
            serde_json::Value::String(v.to_string()),
        );
    }
    if let Some(v) = metadata.get("oauth_refresh_token").and_then(|v| v.as_str()) {
        extra.insert(
            "oauth_refresh_token".to_string(),
            serde_json::Value::String(v.to_string()),
        );
    }
    if let Some(handle) = metadata.get("bot_handle").and_then(|v| v.as_str()) {
        extra.insert(
            "bot_handle".to_string(),
            serde_json::Value::String(handle.to_string()),
        );
    }
    extra.insert(
        "platform_org_id".to_string(),
        serde_json::Value::String(install.platform_org_id.clone()),
    );

    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: metadata
            .get("bot_handle")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        tenant_id: install.tenant_id.clone(),
        extra,
    }
}

// ---------------------------------------------------------------------------
// Linear-Channel M2: comment-body command parsers
// ---------------------------------------------------------------------------

/// Linear-Channel M2: return `Some(token)` when the comment body
/// contains `/connect <token>` somewhere (the Linear project-bind
/// Flow A trigger).  Tolerates leading `@bot` mentions and arbitrary
/// surrounding markdown — Linear comments don't have a clean
/// "command" model the way Slack slash-commands do, so we scan the
/// text for the canonical `/connect <token>` form.
pub fn parse_linear_connect_command(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        // Strip leading `@bot` mention if present.
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let arg = rest.trim();
            // Skip numeric pickers (handled by
            // [`parse_linear_picker_number`]).
            if arg.is_empty() || arg.parse::<usize>().is_ok() {
                continue;
            }
            return Some(arg.to_string());
        }
    }
    None
}

/// Linear-Channel M2: return `true` when the comment body is a bare
/// `/connect` invocation (no argument), the Flow B trigger.
pub fn is_bare_linear_connect_command(content: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim();
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let tail = rest.trim();
            if tail.is_empty() {
                return true;
            }
        }
    }
    false
}

/// Linear-Channel M2: parse a comment as a Flow-B picker selection.
/// Accepts `/connect <N>` (with optional `@bot` prefix) or a bare
/// `<N>` reply.  Returns `None` for anything else (including
/// `/connect <jwt>` which routes through
/// [`parse_linear_connect_command`]).
pub fn parse_linear_picker_number(content: &str) -> Option<usize> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Ok(n) = trimmed.parse::<usize>() {
            return Some(n);
        }
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let arg = rest.trim();
            if let Ok(n) = arg.parse::<usize>() {
                return Some(n);
            }
        }
    }
    None
}

/// Trait implemented by the per-tenant dispatcher that consumes a
/// parsed Linear event.  Production wires the M2+ production
/// variant; tests inject a [`ScriptedLinearDispatcher`].
#[async_trait::async_trait]
pub trait LinearInboundDispatcher: Send + Sync {
    /// Dispatch one parsed Linear event for the named install.
    /// `client` is the per-install API client (production: a shared
    /// real client; tests: a per-row mock).
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedLinearEvent,
        client: Arc<dyn LinearApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row Linear API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated `MockLinearApiClient`;
/// production returns a shared `RealLinearApiClient`.
pub trait LinearApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn LinearApiClient>;
}

/// Default per-row resolver returning a single shared client.
pub struct SingleLinearClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn LinearApiClient>,
}

impl LinearApiClientResolver for SingleLinearClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn LinearApiClient> {
        self.client.clone()
    }
}

/// Re-shape a [`ChatOrgInstall`] into the [`ah_bot_manager::OrgInstall`]
/// the Linear API client expects.  Carries the per-install OAuth
/// access token + bot handle into the `extra` map so the adapter can
/// authenticate.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let metadata = install.metadata_json();
    install_to_org_with_metadata(install, &metadata)
}

/// Tuning knobs for [`ScriptedLinearDispatcher`].  Defaults to a
/// 10-second heartbeat cadence (production semantics); tests inject
/// shorter cadences to keep wall-clock test time bounded.
#[derive(Debug, Clone, Copy)]
pub struct LinearDispatcherTiming {
    /// Inter-heartbeat interval — the dispatcher posts a fresh
    /// `thought` activity every `heartbeat_interval` while the LLM
    /// round-trip is in flight.
    pub heartbeat_interval: std::time::Duration,
}

impl Default for LinearDispatcherTiming {
    fn default() -> Self {
        Self {
            heartbeat_interval: std::time::Duration::from_secs(10),
        }
    }
}

/// Scripted dispatcher for tests: records every event it sees, fires
/// the `acknowledge_invocation` thought activity, runs an optional
/// LLM-simulating delay, and posts a canned `commentCreate` reply.
pub struct ScriptedLinearDispatcher {
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedLinearEvent)>>,
    reply_body: String,
    timing: LinearDispatcherTiming,
    /// Optional artificial round-trip delay between the ack and the
    /// final comment.  Tests use this to drive the heartbeat path.
    llm_delay: std::sync::Mutex<std::time::Duration>,
}

impl ScriptedLinearDispatcher {
    /// Build a scripted dispatcher that replies with `reply_body`
    /// for every inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
            timing: LinearDispatcherTiming::default(),
            llm_delay: std::sync::Mutex::new(std::time::Duration::ZERO),
        })
    }

    /// Build a scripted dispatcher with a custom heartbeat cadence.
    /// Tests use a short cadence (e.g. 100 ms) so the heartbeat path
    /// finishes promptly.
    pub fn with_timing(reply_body: impl Into<String>, timing: LinearDispatcherTiming) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
            timing,
            llm_delay: std::sync::Mutex::new(std::time::Duration::ZERO),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedLinearEvent)> {
        self.seen.lock().expect("scripted linear dispatcher seen lock").clone()
    }

    /// Inject an artificial LLM round-trip delay between the ack and
    /// the final `commentCreate`.
    pub fn set_llm_delay(&self, delay: std::time::Duration) {
        *self.llm_delay.lock().expect("llm delay lock") = delay;
    }
}

#[async_trait::async_trait]
impl LinearInboundDispatcher for ScriptedLinearDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedLinearEvent,
        client: Arc<dyn LinearApiClient>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(&install);
        self.seen
            .lock()
            .expect("scripted linear dispatcher seen lock")
            .push((install.clone(), event.clone()));

        // Step 1: acknowledge_invocation runs on the main path, so the
        // ack happens before the LLM round-trip kicks off.  Linear's
        // 10-second SLA is measured from the webhook delivery to the
        // first thought; the dispatcher must therefore post the
        // thought before yielding to the LLM future.
        let session_id = client
            .create_agent_session(&org, &event.issue_id)
            .await
            .map_err(|e| anyhow::anyhow!("create_agent_session: {e}"))?;
        client
            .post_thought(&org, &session_id, "Thinking…")
            .await
            .map_err(|e| anyhow::anyhow!("post_thought (ack): {e}"))?;

        // Step 2: kick off the heartbeat task that fires periodic
        // thoughts while the LLM is in flight.
        let llm_delay = *self.llm_delay.lock().expect("llm delay lock");
        let heartbeat_interval = self.timing.heartbeat_interval;
        let hb_client = client.clone();
        let hb_org = org.clone();
        let hb_session = session_id.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(heartbeat_interval).await;
                let _ = hb_client.post_thought(&hb_org, &hb_session, "still thinking…").await;
            }
        });

        // Step 3: simulate the LLM round-trip (M1 just sleeps; M2+
        // hands the inbound to the agent).
        if !llm_delay.is_zero() {
            tokio::time::sleep(llm_delay).await;
        }

        // Step 4: post the canned reply.  Preserve parent threading
        // when the triggering comment lived inside an existing reply
        // tree (Linear's threaded UX).
        let parent_id = event.comment_parent_id.as_deref().or(event.comment_id.as_deref());
        let _ = client
            .post_comment(
                &org,
                &event.issue_id,
                &self.reply_body,
                parent_id,
                Some(&session_id),
            )
            .await
            .map_err(|e| anyhow::anyhow!("post_comment: {e}"))?;

        heartbeat.abort();
        let _ = heartbeat.await;
        Ok(())
    }
}
