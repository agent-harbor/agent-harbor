// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resource intent of a retained snapshot, written **through the daemon**
//! by a process in an agent's sandbox
//! (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
//! item 8, option (a)).
//!
//! A durable ZFS snapshot is allocated only after its resource intent is
//! committed to the ledger in `daemon.sqlite` (R1), and its identity is
//! recorded right after (R2); deleting it moves the intent through
//! `terminating` to `terminated` around the exact cleanup
//! (`specs/Task-Resource-Management.md`). `ah agent fs snapshot` runs from
//! agent hooks, often inside the agent's sandbox, which never holds the daemon
//! key and must not open the file. There the snapshot service asks the daemon
//! to write the intent instead, on the daemon's token-only session listener,
//! with the session's capability token (`AH_SESSION_TOKEN`,
//! `AH_DAEMON_SESSION_URL`), and makes the ZFS call itself between the two
//! writes, as the local path does:
//!
//! - `POST {SESSION_SNAPSHOT_INTENTS_PATH}` with a [`RetainedSnapshotIntentPlan`]
//!   commits the intent (R1), or returns the one already committed for the
//!   plan's token;
//! - `GET {…}/{token}` reads it;
//! - `POST {…}/{token}/allocated` with the identity records it (R2);
//! - `POST {…}/{token}/terminating` and `…/terminated` close it.
//!
//! **What the daemon accepts.** Only the intent of a retained snapshot: the
//! plan must be exactly what `ZfsProvider::plan_retained_snapshot` produces
//! for some operation id and dataset ([`RetainedSnapshotIntentPlan::validate`]),
//! and every later call acts only on an intent of that kind. The intent's
//! token is the capability that names it, as the lease id is for the ZFS
//! daemon: it is minted from a fresh operation id, held only in the
//! `SnapshotRef` of whoever took the snapshot, and no route lists the ledger.
//!
//! **No teardown fence.** The local path holds the branch row's write lock
//! across the ZFS call, so stale-owner teardown cannot confirm the resource
//! absent and close the intent just before a delayed allocator creates it.
//! Over the daemon the call happens between two requests. A retained snapshot
//! is a *persistent* intent, which stale-owner reconciliation and lease expiry
//! never tear down (only an explicit deletion by the `SnapshotRef`'s holder
//! does), so nothing races the allocation there.

use std::future::Future;

use ah_fs_snapshots::resource_provider::{validate_embeddable_branch_id, zfs_identity};
use ah_local_db::{ResourceIntent, ResourceIntentPlan, ResourceIntentState, ResourceProvider};
use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

/// The daemon's route for a session's retained-snapshot intents.
pub const SESSION_SNAPSHOT_INTENTS_PATH: &str = "/api/v1/session-snapshot-intents";

/// The resource kind of a retained snapshot's intent: persistent, so only an
/// explicit deletion ends it.
pub const RETAINED_SNAPSHOT_KIND: &str = "persistent-retained-snapshot";

/// The prefix of a retained snapshot's branch id; the operation id follows.
const BRANCH_PREFIX: &str = "retained-snapshot-";
/// The prefix of a retained snapshot's idempotency token; the operation id
/// follows.
const TOKEN_PREFIX: &str = "zfs-retained-snapshot-";

/// The session capability token's variable (`ah_rest_server::data_auth`).
const SESSION_TOKEN_ENV: &str = "AH_SESSION_TOKEN";
/// The daemon's session listener's variable (`ah_rest_server::data_auth`).
const SESSION_URL_ENV: &str = "AH_DAEMON_SESSION_URL";

/// The plan of a retained snapshot's intent, as the client sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedSnapshotIntentPlan {
    /// `retained-snapshot-<operation id>`.
    pub branch_id: String,
    /// The snapshot's full name, `<dataset>@<marker>retained-snapshot-<operation id>`.
    pub planned_name: String,
    /// `zfs-retained-snapshot-<operation id>`.
    pub idempotency_token: String,
}

impl RetainedSnapshotIntentPlan {
    /// The plan of the ledger intent `plan`, when it is a retained snapshot's.
    ///
    /// # Errors
    ///
    /// When `plan` is not a retained snapshot's intent.
    pub fn from_ledger_plan(plan: &ResourceIntentPlan) -> Result<Self> {
        if plan.provider != ResourceProvider::Zfs || plan.resource_kind != RETAINED_SNAPSHOT_KIND {
            bail!("only a retained ZFS snapshot's intent goes through the daemon's route");
        }
        let wire = Self {
            branch_id: plan.branch_id.clone(),
            planned_name: plan.planned_name.clone(),
            idempotency_token: plan.idempotency_token.clone(),
        };
        wire.validate().map_err(anyhow::Error::msg)?;
        Ok(wire)
    }

    /// Whether this is exactly a retained snapshot's plan for one operation
    /// id: the branch id, the token and the snapshot name all carry the same
    /// embeddable operation id, and the name is the one planned for it on its
    /// dataset.
    ///
    /// # Errors
    ///
    /// Why it is not, for the refusal.
    pub fn validate(&self) -> Result<(), String> {
        let operation = self.branch_id.strip_prefix(BRANCH_PREFIX).ok_or_else(|| {
            format!("a retained snapshot's branch id starts with `{BRANCH_PREFIX}`")
        })?;
        validate_embeddable_branch_id(operation).map_err(|error| error.to_string())?;
        if self.idempotency_token != format!("{TOKEN_PREFIX}{operation}") {
            return Err(format!(
                "a retained snapshot's token is `{TOKEN_PREFIX}` and its branch's operation id"
            ));
        }
        let (dataset, _) = self
            .planned_name
            .split_once('@')
            .ok_or_else(|| "a retained snapshot's name is `<dataset>@<snapshot>`".to_string())?;
        if dataset.is_empty()
            || self.planned_name != zfs_identity::plan_snapshot_name(dataset, &self.branch_id)
        {
            return Err("the snapshot name is not the one planned for the branch".to_string());
        }
        Ok(())
    }

    /// The ledger plan this commits.
    #[must_use]
    pub fn to_ledger_plan(&self) -> ResourceIntentPlan {
        ResourceIntentPlan {
            branch_id: self.branch_id.clone(),
            provider: ResourceProvider::Zfs,
            resource_kind: RETAINED_SNAPSHOT_KIND.to_string(),
            planned_name: self.planned_name.clone(),
            idempotency_token: self.idempotency_token.clone(),
        }
    }
}

/// An intent as the daemon's route answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentRecord {
    /// The intent's id.
    pub id: String,
    /// The owning branch.
    pub branch_id: String,
    /// The resource kind ([`RETAINED_SNAPSHOT_KIND`]).
    pub resource_kind: String,
    /// The planned snapshot name.
    pub planned_name: String,
    /// The idempotency token.
    pub idempotency_token: String,
    /// The lifecycle state (`creating`, `running`, `failed`, `terminating`,
    /// `terminated`).
    pub state: String,
    /// The recorded identity, once allocated.
    pub resource_identity: Option<String>,
}

impl From<&ResourceIntent> for IntentRecord {
    fn from(intent: &ResourceIntent) -> Self {
        Self {
            id: intent.id.clone(),
            branch_id: intent.branch_id.clone(),
            resource_kind: intent.resource_kind.clone(),
            planned_name: intent.planned_name.clone(),
            idempotency_token: intent.idempotency_token.clone(),
            state: intent.state.as_db_str().to_string(),
            resource_identity: intent.resource_identity.clone(),
        }
    }
}

impl IntentRecord {
    fn state_is(&self, state: ResourceIntentState) -> bool {
        self.state == state.as_db_str()
    }
}

/// The body of `POST …/{token}/allocated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocatedRequest {
    /// The identity the allocation returned; must be the planned name.
    pub identity: String,
}

/// The transitions `POST …/{token}/{transition}` admits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentTransition {
    /// R2: the snapshot exists under the planned name.
    Allocated,
    /// The exact cleanup is about to run.
    Terminating,
    /// The cleanup ran and the snapshot was confirmed absent.
    Terminated,
}

impl IntentTransition {
    /// The path segment.
    #[must_use]
    pub fn segment(self) -> &'static str {
        match self {
            Self::Allocated => "allocated",
            Self::Terminating => "terminating",
            Self::Terminated => "terminated",
        }
    }

    /// The transition a path segment names.
    #[must_use]
    pub fn from_segment(segment: &str) -> Option<Self> {
        [Self::Allocated, Self::Terminating, Self::Terminated]
            .into_iter()
            .find(|transition| transition.segment() == segment)
    }
}

/// A session's client of the daemon's retained-snapshot intent route.
pub struct SessionSnapshotIntents {
    /// The session listener's root, ending with `/`.
    base: String,
    /// The session's capability token; never logged.
    token: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for SessionSnapshotIntents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSnapshotIntents")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl SessionSnapshotIntents {
    /// The client of this process's session, from `AH_SESSION_TOKEN` and
    /// `AH_DAEMON_SESSION_URL`.
    ///
    /// # Errors
    ///
    /// When either is missing or the URL is not a plain `http://` URL: a
    /// process in a sandbox then has no route to the ledger at all.
    pub fn from_env() -> Result<Self> {
        let token = ah_proc_contain::server_secrets::var(SESSION_TOKEN_ENV)
            .ok()
            .filter(|token| !token.trim().is_empty())
            .with_context(|| {
                format!(
                    "inside an agent's sandbox a retained snapshot's intent is written through \
                     the daemon, and this process holds no session capability token \
                     ({SESSION_TOKEN_ENV})"
                )
            })?;
        let url = std::env::var(SESSION_URL_ENV)
            .ok()
            .filter(|url| !url.trim().is_empty())
            .with_context(|| {
                format!(
                    "inside an agent's sandbox a retained snapshot's intent is written through \
                     the daemon, and this session has no daemon session listener \
                     ({SESSION_URL_ENV}); the session needs a network uplink to it"
                )
            })?;
        Self::new(&url, token.trim())
    }

    /// A client presenting `token` to the session listener named by `url`
    /// (its `…/api/v1`, or its bare origin).
    ///
    /// # Errors
    ///
    /// When `url` is not a plain `http://` URL.
    pub fn new(url: &str, token: &str) -> Result<Self> {
        let mut parsed = url::Url::parse(url.trim())
            .with_context(|| format!("{SESSION_URL_ENV} is not a URL"))?;
        if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some()
        {
            bail!("{SESSION_URL_ENV} must be a plain http:// URL of the daemon's session listener");
        }
        let path = parsed.path().trim_end_matches('/').to_string();
        let path = path.strip_suffix("/api/v1").unwrap_or(&path).to_string();
        parsed.set_path(&format!("{path}/"));
        parsed.set_query(None);
        parsed.set_fragment(None);
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // A proxy configured for the agent's own traffic must not see the
            // token.
            .no_proxy()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            base: parsed.to_string(),
            token: token.to_string(),
            http,
        })
    }

    fn url(&self, rest: &str) -> String {
        format!(
            "{}{}{rest}",
            self.base,
            SESSION_SNAPSHOT_INTENTS_PATH.trim_start_matches('/')
        )
    }

    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        what: &str,
    ) -> Result<Option<T>> {
        let response = request
            .header(
                reqwest::header::AUTHORIZATION,
                format!("AhSessionToken {}", self.token),
            )
            .send()
            .await
            .with_context(|| format!("{what}: calling the daemon's session listener"))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = response.bytes().await.with_context(|| format!("{what}: reading the answer"))?;
        if !status.is_success() {
            let detail = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|value| value.get("detail").and_then(|d| d.as_str()).map(str::to_string))
                .unwrap_or_default();
            bail!("{what}: the daemon answered {status}: {detail}");
        }
        serde_json::from_slice(&body)
            .map(Some)
            .with_context(|| format!("{what}: the daemon's answer is not an intent"))
    }

    /// Commit `plan`'s intent (R1), or read the one already committed for its
    /// token.
    ///
    /// # Errors
    ///
    /// The daemon's refusal, or a transport failure.
    pub async fn commit(&self, plan: &RetainedSnapshotIntentPlan) -> Result<IntentRecord> {
        self.send(
            self.http.post(self.url("")).json(plan),
            "commit the snapshot's intent",
        )
        .await?
        .context("commit the snapshot's intent: the daemon has no such route")
    }

    /// The intent of `token`, `None` when the ledger has none.
    ///
    /// # Errors
    ///
    /// The daemon's refusal, or a transport failure.
    pub async fn get(&self, token: &str) -> Result<Option<IntentRecord>> {
        self.send(
            self.http.get(self.url(&format!("/{token}"))),
            "read the snapshot's intent",
        )
        .await
    }

    /// Move the intent of `token` through `transition`.
    ///
    /// # Errors
    ///
    /// The daemon's refusal (an intent in the wrong state, not a retained
    /// snapshot's, an identity that is not the planned name), or a transport
    /// failure.
    pub async fn transition(
        &self,
        token: &str,
        transition: IntentTransition,
        identity: Option<&str>,
    ) -> Result<IntentRecord> {
        let mut request = self.http.post(self.url(&format!("/{token}/{}", transition.segment())));
        if let Some(identity) = identity {
            request = request.json(&AllocatedRequest {
                identity: identity.to_string(),
            });
        }
        let what = format!("mark the snapshot's intent {}", transition.segment());
        self.send(request, &what)
            .await?
            .with_context(|| format!("{what}: the daemon has no such intent"))
    }

    /// The sandboxed counterpart of the ledger's allocation: commit the intent
    /// through the daemon, run `allocate` (the substrate call, which creates or
    /// adopts the planned snapshot and returns its identity), and record the
    /// identity.
    ///
    /// # Errors
    ///
    /// When the intent is already being torn down, when `allocate` fails (the
    /// intent stays committed, so the reconciler can find what may exist) or
    /// returns another identity, or when a daemon call fails.
    pub async fn provision<T, F, Fut>(
        &self,
        plan: &RetainedSnapshotIntentPlan,
        allocate: F,
    ) -> Result<(T, IntentRecord)>
    where
        F: FnOnce(IntentRecord) -> Fut,
        Fut: Future<Output = Result<(T, String)>>,
    {
        let intent = self.commit(plan).await?;
        if intent.state_is(ResourceIntentState::Terminating)
            || intent.state_is(ResourceIntentState::Terminated)
        {
            bail!(
                "refusing allocation for resource intent '{}' in '{}' state",
                intent.id,
                intent.state
            );
        }
        let (allocated, identity) = allocate(intent.clone()).await?;
        if identity != plan.planned_name {
            bail!(
                "retained ZFS allocation returned '{identity}' instead of planned identity '{}'",
                plan.planned_name
            );
        }
        let intent = self
            .transition(
                &plan.idempotency_token,
                IntentTransition::Allocated,
                Some(&identity),
            )
            .await?;
        Ok((allocated, intent))
    }

    /// The sandboxed counterpart of the confirm-before-terminal cleanup: read
    /// the intent of `token`, check it is the retained snapshot `snapshot_id`
    /// of `branch_id`, then `terminating`, `cleanup`, `confirm_absent`,
    /// `terminated`. A `terminated` intent only re-confirms absence.
    ///
    /// # Errors
    ///
    /// When there is no matching intent, when the cleanup fails, when absence
    /// is not confirmed (the intent stays `terminating`), or when a daemon
    /// call fails.
    pub async fn retire<C, CF, O, OF>(
        &self,
        snapshot_id: &str,
        branch_id: &str,
        token: &str,
        cleanup: C,
        confirm_absent: O,
    ) -> Result<IntentRecord>
    where
        C: FnOnce(IntentRecord) -> CF,
        CF: Future<Output = Result<()>>,
        O: FnOnce(IntentRecord) -> OF,
        OF: Future<Output = Result<bool>>,
    {
        let intent = self
            .get(token)
            .await?
            .context("refusing retained ZFS cleanup without a matching resource intent")?;
        if intent.resource_kind != RETAINED_SNAPSHOT_KIND
            || intent.branch_id != branch_id
            || intent.idempotency_token != token
            || intent.planned_name != snapshot_id
            || intent
                .resource_identity
                .as_deref()
                .is_some_and(|identity| identity != snapshot_id)
        {
            bail!("retained ZFS SnapshotRef does not match its durable resource intent");
        }
        if intent.state_is(ResourceIntentState::Terminated) {
            if !confirm_absent(intent.clone()).await? {
                bail!(
                    "terminal ZFS cleanup replay found its exact target present; refusing to \
                     reissue deletion"
                );
            }
            return Ok(intent);
        }
        let intent = self.transition(token, IntentTransition::Terminating, None).await?;
        cleanup(intent.clone()).await?;
        if !confirm_absent(intent.clone()).await? {
            bail!(
                "ZFS cleanup completed but exact absence was not confirmed; intent remains \
                 terminating"
            );
        }
        self.transition(token, IntentTransition::Terminated, None).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(operation: &str, dataset: &str) -> RetainedSnapshotIntentPlan {
        let branch_id = format!("{BRANCH_PREFIX}{operation}");
        RetainedSnapshotIntentPlan {
            planned_name: zfs_identity::plan_snapshot_name(dataset, &branch_id),
            branch_id,
            idempotency_token: format!("{TOKEN_PREFIX}{operation}"),
        }
    }

    /// The daemon's route commits only the exact shape of a retained
    /// snapshot's plan: one embeddable operation id in all three fields, and
    /// the snapshot name planned for it.
    #[test]
    fn only_a_retained_snapshots_exact_plan_is_valid() {
        let good = plan("op-1", "tank/ws");
        assert_eq!(good.validate(), Ok(()));
        assert_eq!(
            RetainedSnapshotIntentPlan::from_ledger_plan(&good.to_ledger_plan()).expect("valid"),
            good
        );

        let mut other_token = good.clone();
        other_token.idempotency_token = format!("{TOKEN_PREFIX}op-2");
        let mut other_name = good.clone();
        other_name.planned_name =
            zfs_identity::plan_snapshot_name("tank/ws", "retained-snapshot-op-2");
        let mut other_branch = good.clone();
        other_branch.branch_id = "branch-op-1".to_string();
        let mut bad_operation = plan("op 1", "tank/ws");
        bad_operation.planned_name = good.planned_name.clone();
        let mut no_dataset = good.clone();
        no_dataset.planned_name = no_dataset.planned_name.split_once('@').expect("@").1.to_string();
        for bad in [
            other_token,
            other_name,
            other_branch,
            bad_operation,
            no_dataset,
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }

        let mut workspace = good.to_ledger_plan();
        workspace.resource_kind = "clone".to_string();
        assert!(RetainedSnapshotIntentPlan::from_ledger_plan(&workspace).is_err());
    }

    /// The listener's `…/api/v1` and its bare origin name the same root, and
    /// only a plain `http://` URL is accepted.
    #[test]
    fn the_client_takes_the_listeners_root() {
        for url in [
            "http://127.0.0.1:7/api/v1",
            "http://127.0.0.1:7/api/v1/",
            "http://127.0.0.1:7",
        ] {
            let client = SessionSnapshotIntents::new(url, "t").expect("client");
            assert_eq!(
                client.url("/x"),
                "http://127.0.0.1:7/api/v1/session-snapshot-intents/x",
                "{url}"
            );
        }
        assert!(SessionSnapshotIntents::new("https://127.0.0.1:7", "t").is_err());
        assert!(SessionSnapshotIntents::new("http://u:p@127.0.0.1:7", "t").is_err());
        assert!(
            !format!(
                "{:?}",
                SessionSnapshotIntents::new("http://h:1", "secret-token").expect("c")
            )
            .contains("secret-token")
        );
    }
}
