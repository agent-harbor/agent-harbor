// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The switch coordinator of the remote proxy's runtime switching
//! (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Components,
//! ACS-AREQ1).
//!
//! Runtime switching ([`super::injection`]) decides **when** a session moves
//! to another account (a time-bounded limit, or an account that decision Q95
//! holds unhealthy; a single `401` moves nothing and only detours the one
//! request). The coordinator decides **how** the new account reaches the
//! agent, by the agent's measured strategy
//! ([`ah_credentials::switch_strategy`]):
//!
//! - **M1** (OpenCode, Goose): order the session's shim to write the new
//!   account's native login (its placeholder: the device never holds a real
//!   credential), and once it answers `switched`, answer the pending request
//!   with the agent's retryable status, so the agent's retry carries the
//!   login it re-read.
//! - **M2** (where a strategy names it): order the write, serve the pending
//!   request by substitution; the next turn carries the new login.
//! - **M6** (Codex, Gemini CLI, agy, Cursor, Amp, grok, an unmeasured
//!   version, any session without a shim): substitution, as before.
//!
//! The first request of the session after an M1 or M2 order that carries the
//! account identity is checked: the new account's identity means the switch
//! was **adopted**; the old one means it was not, and that agent version is
//! substituted from then on until it is measured again (`switch_not_adopted`).
//! Either way that request is served with the new account's credential.
//!
//! M1′ (a `401` to the agent) is never planned: the strategy has no plan
//! that sends one (decision Q1 is open).
//!
//! Shim channels are attached per capture session by the transport that
//! carries them ([`SwitchCoordinator::attach`]; the device relay in remote
//! mode). A session without one is substituted.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_credentials::held_placeholder::PlaceholderDescriptor;
use ah_credentials::switch_shim::{
    DEFAULT_SWITCH_DEADLINE, NATIVE_FILE_METHOD, RetryableAnswer, SharedShimChannel, ShimMessage,
    SwitchOrder, placeholder_switch_files, retryable_answer, switch_identity,
};
use ah_credentials::switch_strategy::{PendingTurnPlan, StrategyTable};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};

/// What the coordinator decided for the request that met a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SwitchAnswer {
    /// M1: the shim wrote the new login; answer the request with this.
    Retryable(RetryableAnswer),
    /// Serve the request by substitution (replay it with the new account's
    /// credential), for this reason.
    Substitute(SubstituteReason),
}

/// Why a request that met a switch is served by substitution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubstituteReason {
    /// The session has no shim channel.
    NoShim,
    /// The shim runs beside another agent than the session's.
    AgentMismatch,
    /// The agent's strategy is substitution (M6; an unmeasured agent or
    /// version; M1′ awaiting decision Q1 without an M2 next turn).
    Strategy,
    /// This agent version did not adopt an earlier switch.
    NotAdoptedBefore,
    /// No native login of this agent and account can be written.
    NoNativeLogin,
    /// The account has no identity of its own, so adopting it cannot be
    /// observed.
    NoIdentity,
    /// M2: the login was written for the next turn; this request is
    /// substituted.
    NextTurn,
    /// The shim refused or failed the order.
    ShimFailed,
    /// The shim did not answer within the deadline.
    ShimDeadline,
    /// The channel failed.
    ShimChannel,
}

impl SubstituteReason {
    /// A short, stable name for the session's events.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NoShim => "no_shim",
            Self::AgentMismatch => "shim_agent_mismatch",
            Self::Strategy => "strategy_substitution",
            Self::NotAdoptedBefore => "switch_not_adopted_before",
            Self::NoNativeLogin => "no_native_login",
            Self::NoIdentity => "no_distinct_identity",
            Self::NextTurn => "next_turn",
            Self::ShimFailed => "shim_failed",
            Self::ShimDeadline => "shim_deadline",
            Self::ShimChannel => "shim_channel_failed",
        }
    }
}

/// Whether the agent adopted an ordered switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Adoption {
    /// The request carried the new account's identity.
    Adopted {
        /// The new account.
        account: String,
    },
    /// The request still carried another identity; the agent version is
    /// substituted from now on.
    NotAdopted {
        /// The new account.
        account: String,
        /// The agent's version, as its shim reported it.
        version: String,
    },
}

/// A switch whose adoption is still to be seen.
#[derive(Debug, Clone)]
struct PendingAdoption {
    account: String,
    header: &'static str,
    identity: String,
}

/// One session's shim channel and its order state.
struct ShimAttachment {
    channel: SharedShimChannel,
    generation: AtomicU64,
    pending: std::sync::Mutex<Option<PendingAdoption>>,
}

/// The coordinator: the attached shims and the agent versions that did not
/// adopt a switch.
pub(crate) struct SwitchCoordinator {
    table: &'static StrategyTable,
    deadline: Duration,
    shims: std::sync::Mutex<HashMap<String, Arc<ShimAttachment>>>,
    not_adopted: std::sync::Mutex<HashSet<(AgentSoftware, String)>>,
}

impl Default for SwitchCoordinator {
    fn default() -> Self {
        Self::new(StrategyTable::measured(), DEFAULT_SWITCH_DEADLINE)
    }
}

impl SwitchCoordinator {
    /// A coordinator over `table`, waiting `deadline` for a shim's answer.
    pub(crate) fn new(table: &'static StrategyTable, deadline: Duration) -> Self {
        Self {
            table,
            deadline,
            shims: std::sync::Mutex::default(),
            not_adopted: std::sync::Mutex::default(),
        }
    }

    /// Attach `channel` to the capture session its endpoint names, replacing
    /// an earlier one. Returns whether one was replaced.
    pub(crate) fn attach(&self, channel: SharedShimChannel) -> bool {
        let session = channel.endpoint().session.clone();
        let attachment = Arc::new(ShimAttachment {
            channel,
            generation: AtomicU64::new(0),
            pending: std::sync::Mutex::new(None),
        });
        lock(&self.shims).insert(session, attachment).is_some()
    }

    /// Detach the shim of `session` (its channel closed). Returns whether
    /// one was attached.
    pub(crate) fn detach(&self, session: &str) -> bool {
        lock(&self.shims).remove(session).is_some()
    }

    /// Detach `channel` from `session` if it is still the session's shim
    /// (a newer channel that replaced it stays). Returns whether it was
    /// detached.
    pub(crate) fn detach_channel(&self, session: &str, channel: &SharedShimChannel) -> bool {
        let mut shims = lock(&self.shims);
        let current = shims
            .get(session)
            .is_some_and(|attached| Arc::ptr_eq(&attached.channel, channel));
        if current {
            shims.remove(session);
        }
        current
    }

    /// Whether `session` has a shim attached.
    pub(crate) fn has_shim(&self, session: &str) -> bool {
        lock(&self.shims).contains_key(session)
    }

    fn shim(&self, session: &str) -> Option<Arc<ShimAttachment>> {
        lock(&self.shims).get(session).cloned()
    }

    /// The session `session` of `agent` was switched to `to_account`, whose
    /// placeholder login is `to_placeholder`, by a fault to a pending
    /// request: decide how that request is answered, ordering the shim as
    /// the agent's strategy says.
    pub(crate) async fn on_switch(
        &self,
        session: &str,
        agent: AgentSoftware,
        to_account: &str,
        to_placeholder: Option<&PlaceholderDescriptor>,
        now: DateTime<Utc>,
    ) -> SwitchAnswer {
        let Some(shim) = self.shim(session) else {
            return SwitchAnswer::Substitute(SubstituteReason::NoShim);
        };
        let endpoint = shim.channel.endpoint().clone();
        if endpoint.agent != agent {
            return SwitchAnswer::Substitute(SubstituteReason::AgentMismatch);
        }
        let version = endpoint.version.clone().unwrap_or_default();
        if lock(&self.not_adopted).contains(&(agent, version.clone())) {
            return SwitchAnswer::Substitute(SubstituteReason::NotAdoptedBefore);
        }
        let strategy = self.table.lookup(agent, endpoint.version.as_deref());
        let retry_status = match strategy.pending_turn {
            PendingTurnPlan::Substitute => {
                return SwitchAnswer::Substitute(SubstituteReason::Strategy);
            }
            PendingTurnPlan::NativeFileRetryable { status } => Some(status),
            PendingTurnPlan::NativeFileNextTurn => None,
        };
        let Some(descriptor) = to_placeholder else {
            return SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin);
        };
        let Some(files) = placeholder_switch_files(agent, endpoint.root, descriptor, now) else {
            return SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin);
        };
        let Some((header, identity)) = switch_identity(descriptor) else {
            return SwitchAnswer::Substitute(SubstituteReason::NoIdentity);
        };
        let generation = shim.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let order = SwitchOrder {
            session: endpoint.session.clone(),
            key: endpoint.key.clone(),
            generation,
            account: to_account.to_string(),
            method: NATIVE_FILE_METHOD.to_string(),
            files,
            deadline_ms: u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
        };
        let answer = tokio::time::timeout(self.deadline, shim.channel.order(order)).await;
        let reason = match answer {
            Ok(Ok(ShimMessage::Switched {
                session: answered,
                generation: done,
                ..
            })) if answered == endpoint.session && done == generation => None,
            Ok(Ok(ShimMessage::Failed { reason, .. })) => {
                tracing::warn!(
                    capture_session_id = %session,
                    agent = agent.cli_arg(),
                    generation,
                    %reason,
                    "the credential shim refused a switch order; substituting"
                );
                Some(SubstituteReason::ShimFailed)
            }
            Ok(Ok(_)) => Some(SubstituteReason::ShimFailed),
            Ok(Err(error)) => {
                tracing::warn!(
                    capture_session_id = %session,
                    agent = agent.cli_arg(),
                    %error,
                    "the credential shim channel failed; substituting"
                );
                Some(SubstituteReason::ShimChannel)
            }
            Err(_) => Some(SubstituteReason::ShimDeadline),
        };
        if let Some(reason) = reason {
            return SwitchAnswer::Substitute(reason);
        }
        *lock(&shim.pending) = Some(PendingAdoption {
            account: to_account.to_string(),
            header,
            identity,
        });
        match retry_status {
            Some(status) => SwitchAnswer::Retryable(retryable_answer(agent, status)),
            None => SwitchAnswer::Substitute(SubstituteReason::NextTurn),
        }
    }

    /// A request of `session` with the agent's `headers` is about to be
    /// sent: when a switch awaits adoption and the request carries the
    /// account identity, say whether it is the new account's. A request
    /// without the identity header leaves the switch pending.
    pub(crate) fn observe_request(
        &self,
        session: &str,
        headers: &[(String, String)],
    ) -> Option<Adoption> {
        let shim = self.shim(session)?;
        let mut pending = lock(&shim.pending);
        let expected = pending.as_ref()?;
        let carried = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(expected.header))
            .map(|(_, value)| value.trim())?;
        let adopted = carried == expected.identity;
        let account = expected.account.clone();
        *pending = None;
        drop(pending);
        if adopted {
            return Some(Adoption::Adopted { account });
        }
        let endpoint = shim.channel.endpoint();
        let version = endpoint.version.clone().unwrap_or_default();
        tracing::warn!(
            capture_session_id = %session,
            agent = endpoint.agent.cli_arg(),
            %version,
            "the agent did not adopt the switched native login; substituting this version \
             until it is measured again"
        );
        lock(&self.not_adopted).insert((endpoint.agent, version.clone()));
        Some(Adoption::NotAdopted { account, version })
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Every shim here but one is reached over a Unix socket pair.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_credentials::switch_shim::{
        ConfigRoot, LineShimChannel, NativeLoginWriter, ShimChannel, ShimChannelError,
        ShimEndpoint, ShimKey, serve_shim_channel,
    };
    use futures::future::BoxFuture;
    use serde_json::{Value, json};
    use std::path::Path;

    const SESSION: &str = "cs-coordinator-test";

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-27T09:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    fn chatgpt(account_id: &str) -> PlaceholderDescriptor {
        PlaceholderDescriptor::CodexChatgpt {
            account_id: Some(account_id.to_string()),
            plan_type: None,
        }
    }

    fn endpoint(agent: AgentSoftware, version: &str, key: &ShimKey) -> ShimEndpoint {
        ShimEndpoint {
            session: SESSION.to_string(),
            key: key.clone(),
            agent,
            version: Some(version.to_string()),
            root: ConfigRoot::Home,
        }
    }

    /// A real shim serving `home` over a socket pair, attached to a fresh
    /// coordinator.
    fn coordinator_with_shim(
        agent: AgentSoftware,
        version: &str,
        home: &Path,
    ) -> (
        SwitchCoordinator,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let key = ShimKey::generate();
        let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
        let root = home.to_path_buf();
        let shim_key = key.clone();
        let shim = tokio::spawn(async move {
            let mut writer = NativeLoginWriter::new(&root, SESSION, shim_key)?;
            let (reader, output) = shim_side.into_split();
            serve_shim_channel(reader, output, &mut writer).await
        });
        let (reader, writer) = proxy_side.into_split();
        let coordinator = SwitchCoordinator::default();
        assert!(!coordinator.attach(Arc::new(LineShimChannel::new(
            endpoint(agent, version, &key),
            reader,
            writer,
        ))));
        (coordinator, shim)
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).expect("read")).expect("json")
    }

    fn headers(account_id: &str) -> Vec<(String, String)> {
        vec![
            (
                "authorization".to_string(),
                "Bearer placeholder".to_string(),
            ),
            ("ChatGPT-Account-Id".to_string(), account_id.to_string()),
        ]
    }

    #[tokio::test]
    async fn opencode_switch_writes_the_login_answers_503_and_sees_it_adopted() {
        let home = tempfile::tempdir().expect("home");
        let auth = home.path().join(".local/share/opencode/auth.json");
        std::fs::create_dir_all(auth.parent().expect("dir")).expect("dir");
        std::fs::write(
            &auth,
            json!({"openai": {"type": "oauth", "accountId": "acct-a"},
                   "anthropic": {"type": "api", "key": "fake-key"}})
            .to_string(),
        )
        .expect("auth");
        let (coordinator, _shim) =
            coordinator_with_shim(AgentSoftware::Opencode, "1.19.0", home.path());

        let answer = coordinator
            .on_switch(
                SESSION,
                AgentSoftware::Opencode,
                "account-b",
                Some(&chatgpt("acct-b")),
                now(),
            )
            .await;
        let SwitchAnswer::Retryable(answer) = answer else {
            panic!("not M1: {answer:?}");
        };
        assert_eq!(answer.status, 503);
        let body: Value = serde_json::from_slice(&answer.body).expect("json");
        assert_eq!(body["error"]["code"], "server_unavailable");
        let stored = read_json(&auth);
        assert_eq!(stored["openai"]["accountId"], "acct-b");
        assert_eq!(stored["anthropic"]["key"], "fake-key");

        // A request without the identity header leaves the switch pending.
        assert_eq!(
            coordinator.observe_request(SESSION, &[("accept".into(), "*/*".into())]),
            None
        );
        assert_eq!(
            coordinator.observe_request(SESSION, &headers("acct-b")),
            Some(Adoption::Adopted {
                account: "account-b".to_string()
            })
        );
        // Seen once.
        assert_eq!(
            coordinator.observe_request(SESSION, &headers("acct-b")),
            None
        );
    }

    #[tokio::test]
    async fn a_goose_retry_with_the_old_account_demotes_the_version_to_substitution() {
        let home = tempfile::tempdir().expect("home");
        let (coordinator, _shim) =
            coordinator_with_shim(AgentSoftware::Goose, "1.50.1", home.path());
        let answer = coordinator
            .on_switch(
                SESSION,
                AgentSoftware::Goose,
                "account-b",
                Some(&chatgpt("acct-b")),
                now(),
            )
            .await;
        assert!(matches!(
            answer,
            SwitchAnswer::Retryable(RetryableAnswer { status: 503, .. })
        ));
        let tokens = home.path().join(".config/goose/chatgpt_codex/tokens.json");
        assert_eq!(read_json(&tokens)["account_id"], "acct-b");

        assert_eq!(
            coordinator.observe_request(SESSION, &headers("acct-a")),
            Some(Adoption::NotAdopted {
                account: "account-b".to_string(),
                version: "1.50.1".to_string()
            })
        );
        // From then on that version is substituted, without an order.
        let before = std::fs::read(&tokens).expect("tokens");
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Goose,
                    "account-c",
                    Some(&chatgpt("acct-c")),
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::NotAdoptedBefore)
        );
        assert_eq!(std::fs::read(&tokens).expect("tokens"), before);
    }

    /// Claude Code and grok never get M1′ (a 401), nor M1: grok is
    /// substituted, Claude Code's M2 has no native login writer yet and is
    /// substituted too. Neither shim is ordered to write anything.
    #[tokio::test]
    async fn claude_code_and_grok_never_get_a_401_or_a_retryable_answer() {
        for (agent, version) in [
            (AgentSoftware::Claude, "2.1.300"),
            (AgentSoftware::Claude, "2.1.140"),
            (AgentSoftware::Grok, "1.0.52"),
            (AgentSoftware::Grok, "0.2.82"),
        ] {
            let home = tempfile::tempdir().expect("home");
            let (coordinator, _shim) = coordinator_with_shim(agent, version, home.path());
            let descriptors = [
                chatgpt("acct-b"),
                PlaceholderDescriptor::GrokOidc {
                    issuer: "https://auth.x.ai".to_string(),
                    client_id: "fake-client".to_string(),
                },
                PlaceholderDescriptor::ClaudeAiOauth {
                    scopes: vec!["user:inference".to_string()],
                    subscription_type: None,
                    rate_limit_tier: None,
                },
            ];
            for descriptor in &descriptors {
                let answer = coordinator
                    .on_switch(SESSION, agent, "account-b", Some(descriptor), now())
                    .await;
                assert!(
                    matches!(answer, SwitchAnswer::Substitute(_)),
                    "{agent:?} {version}: {answer:?}"
                );
            }
            assert_eq!(
                std::fs::read_dir(home.path()).expect("home").count(),
                0,
                "{agent:?}: nothing was written"
            );
        }
    }

    #[tokio::test]
    async fn substitution_agents_and_unmeasured_versions_are_not_ordered() {
        for (agent, version) in [
            (AgentSoftware::Codex, "0.162.1"),
            (AgentSoftware::Gemini, "0.64.0"),
            (AgentSoftware::AntiGravity, "1.4.7"),
            (AgentSoftware::CursorCli, "2026.10.14-941492e"),
            (AgentSoftware::Opencode, "1.20.0"),
            (AgentSoftware::Goose, "1.45.0"),
        ] {
            let home = tempfile::tempdir().expect("home");
            let (coordinator, _shim) = coordinator_with_shim(agent, version, home.path());
            assert_eq!(
                coordinator
                    .on_switch(SESSION, agent, "account-b", Some(&chatgpt("acct-b")), now())
                    .await,
                SwitchAnswer::Substitute(SubstituteReason::Strategy),
                "{agent:?} {version}"
            );
            assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
        }
    }

    #[tokio::test]
    async fn without_a_shim_or_an_observable_identity_the_request_is_substituted() {
        let coordinator = SwitchCoordinator::default();
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Opencode,
                    "b",
                    Some(&chatgpt("acct-b")),
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::NoShim)
        );
        let home = tempfile::tempdir().expect("home");
        let (coordinator, _shim) =
            coordinator_with_shim(AgentSoftware::Opencode, "1.19.0", home.path());
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Goose,
                    "b",
                    Some(&chatgpt("acct-b")),
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::AgentMismatch)
        );
        assert_eq!(
            coordinator.on_switch(SESSION, AgentSoftware::Opencode, "b", None, now()).await,
            SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin)
        );
        let anonymous = PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: None,
        };
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Opencode,
                    "b",
                    Some(&anonymous),
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::NoIdentity)
        );
        assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
        assert!(coordinator.detach(SESSION));
        assert!(!coordinator.has_shim(SESSION));
    }

    /// A shim that never answers, or one whose channel fails.
    struct SilentShim {
        endpoint: ShimEndpoint,
        fail: bool,
    }

    impl ShimChannel for SilentShim {
        fn endpoint(&self) -> &ShimEndpoint {
            &self.endpoint
        }
        fn order(
            &self,
            _order: SwitchOrder,
        ) -> BoxFuture<'_, Result<ShimMessage, ShimChannelError>> {
            let fail = self.fail;
            Box::pin(async move {
                if fail {
                    return Err(ShimChannelError::Io(std::io::Error::other("closed")));
                }
                futures::future::pending().await
            })
        }
    }

    /// A link that ends detaches only its own channel: a newer channel of
    /// the session that replaced it stays attached.
    #[test]
    fn a_replaced_channel_detaches_nothing() {
        let coordinator = SwitchCoordinator::default();
        let key = ShimKey::generate();
        let older: SharedShimChannel = Arc::new(SilentShim {
            endpoint: endpoint(AgentSoftware::Goose, "1.50.1", &key),
            fail: false,
        });
        let newer: SharedShimChannel = Arc::new(SilentShim {
            endpoint: endpoint(AgentSoftware::Goose, "1.50.1", &key),
            fail: false,
        });
        assert!(!coordinator.attach(Arc::clone(&older)));
        assert!(coordinator.attach(Arc::clone(&newer)));
        assert!(!coordinator.detach_channel(SESSION, &older));
        assert!(coordinator.has_shim(SESSION));
        assert!(coordinator.detach_channel(SESSION, &newer));
        assert!(!coordinator.has_shim(SESSION));
        assert!(!coordinator.detach_channel(SESSION, &newer));
    }

    #[tokio::test]
    async fn a_shim_that_fails_or_misses_the_deadline_is_substituted() {
        for (fail, reason) in [
            (false, SubstituteReason::ShimDeadline),
            (true, SubstituteReason::ShimChannel),
        ] {
            let coordinator =
                SwitchCoordinator::new(StrategyTable::measured(), Duration::from_millis(50));
            let key = ShimKey::generate();
            coordinator.attach(Arc::new(SilentShim {
                endpoint: endpoint(AgentSoftware::Opencode, "1.19.0", &key),
                fail,
            }));
            assert_eq!(
                coordinator
                    .on_switch(
                        SESSION,
                        AgentSoftware::Opencode,
                        "b",
                        Some(&chatgpt("acct-b")),
                        now()
                    )
                    .await,
                SwitchAnswer::Substitute(reason)
            );
            // Nothing awaits adoption after a failed order.
            assert_eq!(
                coordinator.observe_request(SESSION, &headers("acct-a")),
                None
            );
        }
    }

    #[tokio::test]
    async fn a_refusing_shim_is_substituted() {
        // The shim serves another session: it refuses the order.
        let home = tempfile::tempdir().expect("home");
        let key = ShimKey::generate();
        let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
        let root = home.path().to_path_buf();
        let shim_key = key.clone();
        let _shim = tokio::spawn(async move {
            let mut writer = NativeLoginWriter::new(&root, "cs-another", shim_key)?;
            let (reader, output) = shim_side.into_split();
            serve_shim_channel(reader, output, &mut writer).await
        });
        let (reader, writer) = proxy_side.into_split();
        let coordinator = SwitchCoordinator::default();
        coordinator.attach(Arc::new(LineShimChannel::new(
            endpoint(AgentSoftware::Opencode, "1.19.0", &key),
            reader,
            writer,
        )));
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Opencode,
                    "b",
                    Some(&chatgpt("acct-b")),
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::ShimFailed)
        );
        assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
    }
}
