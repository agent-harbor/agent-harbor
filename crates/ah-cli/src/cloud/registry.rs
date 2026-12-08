// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device side of the cloud-session registry
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)",
//! "Local store" and "Reaching the hub").
//!
//! [`Registry`] is what the `ah cloud` commands write each session record
//! through:
//!
//! 1. the record is merged into the **local** table first (`cloud_sessions`
//!    in the CLI's own database, `Database::default_path()`), by the record's
//!    one merge rule; a conflict refuses the write and nothing is stored;
//! 2. then every record the hub has not acknowledged (this one included) is
//!    pushed to the **hub**, the `[servers.<name>]` named by
//!    `cloud.registry-server`, with a 5-second timeout per request. The
//!    hub's answer is merged back and marks the rows shared. When the hub
//!    cannot be reached the rows stay unshared, and the next contact (a later
//!    write, a [`Registry::share_pending`] or a [`Registry::list_registry`])
//!    sends them again.
//!
//! An empty `cloud.registry-server` makes the registry local only.
//! [`Registry::list_registry`] reads the hub when one is configured and
//! reachable, and the local table otherwise; its answer says which
//! ([`RegistryView`]) and, for the local table, how old its newest
//! observation is.
//!
//! The hub transport is the [`RegistryHub`] trait; production uses
//! [`RestRegistryHub`], the configured server's REST client
//! (`crate::server_access`), so its credential is presented and renewed like
//! every other REST call. No record holds a secret, and no error here
//! carries a credential.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::cloud_account::{
    CLOUD_ACCOUNT_MAX_RECORDS, CloudAccountRecord, CloudAccountUsageRecord, CloudPreflightRecord,
    InvalidAccountRecord,
};
use ah_domain_types::cloud_session::{
    CLOUD_SESSIONS_MAX_RECORDS, CLOUD_SESSIONS_PATH, CloudSessionFilter, CloudSessionRecord,
    CloudSessionsExchange, InvalidRecord, MergeConflict,
};
use ah_local_db::{
    CloudAccountRecordStore, CloudSessionStore, DEFAULT_TENANT_ID, Database, PoolConfig,
};
use serde::Serialize;

use crate::server_access::ServerAccessContext;

/// How long one request to the hub may take (spec § Registry, "Reaching the
/// hub").
pub const HUB_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the hub did not take or answer a request. Never carries a credential.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HubError {
    /// No answer, a transport failure, a timeout or a server-side failure:
    /// the records are sent again at the next contact.
    #[error("the hub {server} cannot be reached: {reason}")]
    Unreachable {
        /// The configured server name.
        server: String,
        /// Why.
        reason: String,
    },
    /// The hub answered `400`: it refuses the batch (a conflict or an
    /// invalid record), naming the session and the field.
    #[error("the hub {server} refused the records: {reason}")]
    Refused {
        /// The configured server name.
        server: String,
        /// The hub's reason.
        reason: String,
    },
}

/// The hub's side of the registry: `POST` and `GET /api/v1/cloud-sessions`.
#[async_trait::async_trait]
pub trait RegistryHub: Send + Sync {
    /// Merge `batch` (at most 500 records) and answer the merged records.
    async fn exchange(
        &self,
        batch: &CloudSessionsExchange,
    ) -> Result<CloudSessionsExchange, HubError>;

    /// The hub's records that pass `filter`.
    async fn list(&self, filter: &CloudSessionFilter) -> Result<Vec<CloudSessionRecord>, HubError>;

    /// The hub's preflight records and usage readings of `account` (CLD-M3,
    /// spec § "Records in the registry"). A hub that keeps none answers
    /// none, which is the default.
    async fn list_account(&self, account: &str) -> Result<CloudSessionsExchange, HubError> {
        let _ = account;
        Ok(CloudSessionsExchange::default())
    }
}

/// [`RegistryHub`] over a configured server's REST client.
pub struct RestRegistryHub {
    server: String,
    client: ah_rest_client::RestClient,
}

impl RestRegistryHub {
    /// The hub `server` names (a `[servers.<name>]` entry, or a URL), with
    /// the credential [`crate::server_access::resolve_server_access`]
    /// resolves for it.
    pub fn resolve(server: &str, context: &ServerAccessContext) -> anyhow::Result<Self> {
        let client = crate::server_access::resolve_server_access(server, context)
            .and_then(|access| access.rest_client(ah_rest_client::AuthConfig::default()))?;
        Ok(Self {
            server: server.to_string(),
            client,
        })
    }

    async fn request<T, B>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T, HubError>
    where
        T: serde::de::DeserializeOwned,
        B: Serialize,
    {
        let request = self.client.request_json_with_headers::<T, B>(
            method,
            path,
            reqwest::header::HeaderMap::new(),
            body,
        );
        match tokio::time::timeout(HUB_TIMEOUT, request).await {
            Ok(Ok(answer)) => Ok(answer),
            // The client's error names the status and the server's problem
            // details, never the request's credential.
            Ok(Err(ah_rest_client::RestClientError::ServerError { status, details }))
                if status == reqwest::StatusCode::BAD_REQUEST =>
            {
                Err(HubError::Refused {
                    server: self.server.clone(),
                    reason: details.describe_with_status(Some(status.as_u16())),
                })
            }
            Ok(Err(error)) => Err(HubError::Unreachable {
                server: self.server.clone(),
                reason: error.to_string(),
            }),
            Err(_) => Err(HubError::Unreachable {
                server: self.server.clone(),
                reason: format!("no answer within {} seconds", HUB_TIMEOUT.as_secs()),
            }),
        }
    }
}

#[async_trait::async_trait]
impl RegistryHub for RestRegistryHub {
    async fn exchange(
        &self,
        batch: &CloudSessionsExchange,
    ) -> Result<CloudSessionsExchange, HubError> {
        self.request(
            reqwest::Method::POST,
            &format!("/api/v1{CLOUD_SESSIONS_PATH}"),
            Some(batch),
        )
        .await
    }

    async fn list(&self, filter: &CloudSessionFilter) -> Result<Vec<CloudSessionRecord>, HubError> {
        // The serializer is not `Send`; it is dropped before the await.
        let query = {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            if let Some(account) = &filter.account {
                query.append_pair("account", account);
            }
            if let Some(batch_id) = &filter.batch_id {
                query.append_pair("batch_id", batch_id);
            }
            if let Some(state) = filter.state {
                query.append_pair("state", state.as_str());
            }
            query.finish()
        };
        let path = if query.is_empty() {
            format!("/api/v1{CLOUD_SESSIONS_PATH}")
        } else {
            format!("/api/v1{CLOUD_SESSIONS_PATH}?{query}")
        };
        self.request::<CloudSessionsExchange, ()>(reqwest::Method::GET, &path, None)
            .await
            .map(|answer| answer.records)
    }

    async fn list_account(&self, account: &str) -> Result<CloudSessionsExchange, HubError> {
        let query = {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.append_pair("account", account);
            query.finish()
        };
        self.request::<CloudSessionsExchange, ()>(
            reqwest::Method::GET,
            &format!("/api/v1{CLOUD_SESSIONS_PATH}?{query}"),
            None,
        )
        .await
    }
}

/// The `[cloud]` section of the user configuration at `user_config_path`:
/// `None` when the file or the section is absent. A file that cannot be read
/// or parsed, or a section that is not valid, is an error that never quotes
/// the file's contents.
pub fn configured_cloud_section(
    user_config_path: &Path,
) -> anyhow::Result<Option<ah_config_types::cloud::CloudConfig>> {
    let text = match std::fs::read_to_string(user_config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(
                anyhow::Error::new(error).context(format!("read {}", user_config_path.display()))
            );
        }
    };
    let document: toml::Value = toml::from_str(&text)
        // The parser's error can quote a configuration line.
        .map_err(|_| anyhow::anyhow!("{} does not parse", user_config_path.display()))?;
    let Some(section) = document.get(ah_config_types::cloud::SECTION) else {
        return Ok(None);
    };
    section.clone().try_into().map(Some).map_err(|_| {
        anyhow::anyhow!(
            "[{}] of {} is not valid",
            ah_config_types::cloud::SECTION,
            user_config_path.display()
        )
    })
}

/// The configured registry server (`cloud.registry-server` of the user
/// configuration at `user_config_path`): `None` when the file, the key or
/// its value is absent or empty. Read from the user configuration only, as
/// `credentials.account-limits.sync-server` is
/// (`ah_config_types::cloud`).
pub fn configured_registry_server(user_config_path: &Path) -> anyhow::Result<Option<String>> {
    let text = match std::fs::read_to_string(user_config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(
                anyhow::Error::new(error).context(format!("read {}", user_config_path.display()))
            );
        }
    };
    let document: toml::Value = toml::from_str(&text)
        // The parser's error can quote a configuration line.
        .map_err(|_| anyhow::anyhow!("{} does not parse", user_config_path.display()))?;
    let Some(section) = document.get(ah_config_types::cloud::SECTION) else {
        return Ok(None);
    };
    let section: ah_config_types::cloud::CloudConfig =
        section.clone().try_into().map_err(|_| {
            anyhow::anyhow!(
                "[{}] of {} is not valid; {} names a [servers.<name>] entry",
                ah_config_types::cloud::SECTION,
                user_config_path.display(),
                ah_config_types::cloud::REGISTRY_SERVER_KEY
            )
        })?;
    let Some(name) = section.registry_server() else {
        return Ok(None);
    };
    if name.contains("://") {
        anyhow::bail!(
            "{} names a [servers.<name>] entry, not a URL; register the server with `ah servers \
             add`",
            ah_config_types::cloud::REGISTRY_SERVER_KEY
        );
    }
    Ok(Some(name.to_string()))
}

/// Which copy a listing read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryView {
    /// The hub's table.
    Hub,
    /// This device's table.
    Local,
}

/// Whether this device's records reached the hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Sharing {
    /// No hub is configured: the registry is local only.
    LocalOnly,
    /// The hub holds every record of this device.
    Shared,
    /// Some records are not on the hub yet; they are sent again at the next
    /// contact.
    NotYetShared {
        /// Why, without any credential.
        reason: String,
    },
}

/// The answer of [`Registry::record`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryWrite {
    /// The record as the local table now holds it.
    pub record: CloudSessionRecord,
    /// Whether it (and every earlier unshared record) reached the hub.
    pub sharing: Sharing,
}

/// The answer of [`Registry::list_registry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryListing {
    /// Which copy answered.
    pub view: RegistryView,
    /// The records that pass the filter, ordered by session id.
    pub records: Vec<CloudSessionRecord>,
    /// For the local view: how long ago (milliseconds) the newest record of
    /// the local table was read from the API; `None` for the hub's view or
    /// an empty table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_age_ms: Option<i64>,
    /// For a local view while a hub is configured: why the hub was not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_unavailable: Option<String>,
}

/// Why a registry operation failed. A hub that cannot be reached is not one
/// of them: that is [`Sharing::NotYetShared`] or a local listing.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// The local copy holds a different value of a launch fact; nothing was
    /// written.
    #[error(transparent)]
    Conflict(MergeConflict),
    /// The record may not be stored; nothing was written.
    #[error(transparent)]
    Invalid(InvalidRecord),
    /// A preflight record or usage reading may not be stored; nothing was
    /// written.
    #[error(transparent)]
    InvalidAccount(InvalidAccountRecord),
    /// The local database failed, or could not be opened.
    #[error("the local cloud-session registry: {0}")]
    Database(ah_local_db::Error),
}

impl From<ah_local_db::Error> for RegistryError {
    fn from(error: ah_local_db::Error) -> Self {
        match error {
            ah_local_db::Error::CloudSessionConflict(conflict) => Self::Conflict(conflict),
            ah_local_db::Error::CloudSessionInvalid(invalid) => Self::Invalid(invalid),
            ah_local_db::Error::CloudAccountInvalid(invalid) => Self::InvalidAccount(invalid),
            other => Self::Database(other),
        }
    }
}

/// The configured hub, as far as it could be resolved.
enum HubSetting {
    /// None configured: local only.
    None,
    /// A transport to it.
    Hub(Arc<dyn RegistryHub>),
    /// Configured but not resolvable (an unknown catalog entry): every
    /// write stays unshared with this reason.
    Unresolvable(String),
}

/// What one exchange with the hub did.
enum Sent {
    /// The hub merged the records and its answer is merged back.
    Done,
    /// No answer; the records stay unshared.
    Unreachable(String),
    /// The hub (or its answer) refused the batch; the records stay unshared.
    Refused(String),
}

/// The device's registry: the local table and, when configured, the hub
/// (module docs).
pub struct Registry {
    db: Database,
    org_id: String,
    hub: HubSetting,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Registry {
    /// A registry over the local database at `db_path` (created and migrated
    /// when absent) and `hub`, if any.
    pub async fn open(
        db_path: &Path,
        hub: Option<Arc<dyn RegistryHub>>,
    ) -> Result<Self, RegistryError> {
        let db = Database::open_sqlite_path(db_path, &PoolConfig::default()).await?;
        Ok(Self {
            db,
            org_id: DEFAULT_TENANT_ID.to_string(),
            hub: hub.map_or(HubSetting::None, HubSetting::Hub),
        })
    }

    /// The registry the CLI uses: the local table in
    /// `Database::default_path()`, and the hub `cloud.registry-server` names
    /// in the user configuration of `context` ([`Self::open_configured`]).
    pub async fn from_config(context: &ServerAccessContext) -> Result<Self, RegistryError> {
        let path = Database::default_path()?;
        Self::open_configured(&path, context).await
    }

    /// A registry over the local database at `db_path` and the hub
    /// `cloud.registry-server` names in the user configuration of `context`.
    /// A configured hub that cannot be resolved (a key that cannot be read,
    /// a URL instead of a catalog name, an unknown catalog entry) leaves
    /// every record unshared, with the reason, rather than failing the
    /// command (spec § Registry, "Reaching the hub").
    pub async fn open_configured(
        db_path: &Path,
        context: &ServerAccessContext,
    ) -> Result<Self, RegistryError> {
        let mut registry = Self::open(db_path, None).await?;
        registry.hub = match configured_registry_server(&context.user_config_path) {
            Ok(None) => HubSetting::None,
            Err(error) => {
                HubSetting::Unresolvable(format!("the registry hub cannot be resolved: {error:#}"))
            }
            Ok(Some(server)) => match RestRegistryHub::resolve(&server, context) {
                Ok(hub) => HubSetting::Hub(Arc::new(hub)),
                Err(error) => HubSetting::Unresolvable(format!(
                    "the hub {server} cannot be reached: {error:#}"
                )),
            },
        };
        Ok(registry)
    }

    fn store(&self) -> CloudSessionStore<'_> {
        CloudSessionStore::new(self.db.pool())
    }

    fn accounts(&self) -> CloudAccountRecordStore<'_> {
        CloudAccountRecordStore::new(self.db.pool())
    }

    /// Write preflight records and usage readings (CLD-M3, spec § "Records
    /// in the registry"): merged into the local table first, all or nothing,
    /// then shared with the hub like the session records.
    pub async fn record_account(
        &self,
        records: &[CloudAccountRecord],
    ) -> Result<Sharing, RegistryError> {
        self.accounts().merge(&self.org_id, records, now_ms()).await?;
        self.share_pending().await
    }

    /// Read `account`'s records from the hub, when one is configured and
    /// answers, into the local table (so the launcher decides from what every
    /// host recorded). A hub that cannot be reached, or an answer that does
    /// not store, leaves the local copy as it is and is answered as the
    /// reason; it never fails the command.
    pub async fn refresh_account(&self, account: &str) -> Result<Option<String>, RegistryError> {
        let hub = match &self.hub {
            HubSetting::None => return Ok(None),
            HubSetting::Unresolvable(reason) => return Ok(Some(reason.clone())),
            HubSetting::Hub(hub) => hub,
        };
        if let Sharing::NotYetShared { reason } = self.share_pending().await? {
            tracing::warn!(%reason, "cloud registry: records not yet shared");
        }
        let answer = match hub.list_account(account).await {
            Ok(answer) => answer,
            Err(error) => return Ok(Some(error.to_string())),
        };
        let records = account_records_of(&answer);
        match self.accounts().merge_from_hub(&self.org_id, &records, now_ms()).await {
            Ok(_) => Ok(None),
            Err(ah_local_db::Error::CloudAccountInvalid(invalid)) => Ok(Some(format!(
                "the hub's account records are not storable: {invalid}"
            ))),
            Err(error) => Err(error.into()),
        }
    }

    /// The local preflight records of `account`, newest first.
    pub async fn preflights(
        &self,
        account: &str,
    ) -> Result<Vec<CloudPreflightRecord>, RegistryError> {
        Ok(self.accounts().preflights(&self.org_id, account).await?)
    }

    /// The local usage reading of `account`.
    pub async fn usage(
        &self,
        account: &str,
    ) -> Result<Option<CloudAccountUsageRecord>, RegistryError> {
        Ok(self.accounts().usage(&self.org_id, account).await?)
    }

    /// Write `record`: merge it into the local table first, then share every
    /// unshared record with the hub (module docs). A conflict with the local
    /// copy, or an invalid record, fails and writes nothing; a hub that
    /// cannot be reached is [`Sharing::NotYetShared`].
    pub async fn record(
        &self,
        record: &CloudSessionRecord,
    ) -> Result<RegistryWrite, RegistryError> {
        let mut record = record.clone();
        record.normalize_branches();
        self.store().merge(&self.org_id, &record, now_ms()).await?;
        let sharing = self.share_pending().await?;
        // The hub's answer may have added to it (another device's branches).
        let record = self
            .store()
            .get(&self.org_id, &record.session_id)
            .await?
            .map(|stored| stored.record)
            .unwrap_or(record);
        Ok(RegistryWrite { record, sharing })
    }

    /// Write several records (`ah cloud list`): each is merged into the local
    /// table first, then every unshared record goes to the hub in one
    /// contact. A conflict or an invalid record fails at that record; the
    /// records merged before it stay written.
    pub async fn record_all(
        &self,
        records: &[CloudSessionRecord],
    ) -> Result<Sharing, RegistryError> {
        for record in records {
            let mut record = record.clone();
            record.normalize_branches();
            self.store().merge(&self.org_id, &record, now_ms()).await?;
        }
        self.share_pending().await
    }

    /// The local copy of `session_id`.
    pub async fn get_local(
        &self,
        session_id: &str,
    ) -> Result<Option<CloudSessionRecord>, RegistryError> {
        Ok(self.store().get(&self.org_id, session_id).await?.map(|stored| stored.record))
    }

    /// The local records that pass `filter` (the hub is not read).
    pub async fn list_local(
        &self,
        filter: &CloudSessionFilter,
    ) -> Result<Vec<CloudSessionRecord>, RegistryError> {
        Ok(self
            .store()
            .list(&self.org_id, filter)
            .await?
            .into_iter()
            .map(|stored| stored.record)
            .collect())
    }

    /// The local database, for the tables that live beside the registry (the
    /// watcher's, `ah_local_db::CloudWatchStore`).
    pub fn database(&self) -> &Database {
        &self.db
    }

    /// The tenant the local rows are kept under.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    /// The local records the hub has not acknowledged.
    pub async fn unshared(&self) -> Result<Vec<CloudSessionRecord>, RegistryError> {
        Ok(self.store().unshared(&self.org_id).await?)
    }

    /// Send every unshared record to the hub, in batches of at most 500, and
    /// merge its answers back. A batch the hub refuses is retried one record
    /// at a time, so one conflicting record does not hold back the others;
    /// the refused records stay unshared and are named in the reason.
    pub async fn share_pending(&self) -> Result<Sharing, RegistryError> {
        let hub = match &self.hub {
            HubSetting::None => return Ok(Sharing::LocalOnly),
            HubSetting::Unresolvable(reason) => {
                return Ok(Sharing::NotYetShared {
                    reason: reason.clone(),
                });
            }
            HubSetting::Hub(hub) => hub,
        };
        let pending = self.unshared().await?;
        let mut refused = Vec::new();
        for chunk in pending.chunks(CLOUD_SESSIONS_MAX_RECORDS) {
            match self.send(hub.as_ref(), chunk).await? {
                Sent::Done => {}
                Sent::Unreachable(reason) => return Ok(Sharing::NotYetShared { reason }),
                Sent::Refused(_) => {
                    for record in chunk {
                        match self.send(hub.as_ref(), std::slice::from_ref(record)).await? {
                            Sent::Done => {}
                            Sent::Unreachable(reason) => {
                                return Ok(Sharing::NotYetShared { reason });
                            }
                            Sent::Refused(reason) => refused.push(reason),
                        }
                    }
                }
            }
        }
        let pending = self.accounts().unshared(&self.org_id).await?;
        for chunk in pending.chunks(CLOUD_ACCOUNT_MAX_RECORDS) {
            match self.send_accounts(hub.as_ref(), chunk).await? {
                Sent::Done => {}
                Sent::Unreachable(reason) => return Ok(Sharing::NotYetShared { reason }),
                Sent::Refused(_) => {
                    for record in chunk {
                        match self.send_accounts(hub.as_ref(), std::slice::from_ref(record)).await?
                        {
                            Sent::Done => {}
                            Sent::Unreachable(reason) => {
                                return Ok(Sharing::NotYetShared { reason });
                            }
                            Sent::Refused(reason) => refused.push(reason),
                        }
                    }
                }
            }
        }
        if !pending.is_empty() && !self.accounts().unshared(&self.org_id).await?.is_empty() {
            // The hub answered without them (a hub built before CLD-M3): they
            // stay unshared until it is upgraded.
            refused.push("the hub did not take the preflight records or usage readings".to_owned());
        }
        Ok(if refused.is_empty() {
            Sharing::Shared
        } else {
            Sharing::NotYetShared {
                reason: refused.join("; "),
            }
        })
    }

    /// One exchange of account records with `hub`, merging the answer back.
    async fn send_accounts(
        &self,
        hub: &dyn RegistryHub,
        records: &[CloudAccountRecord],
    ) -> Result<Sent, RegistryError> {
        let mut batch = CloudSessionsExchange::default();
        for record in records {
            match record {
                CloudAccountRecord::Preflight(p) => batch.preflights.push(p.clone()),
                CloudAccountRecord::Usage(u) => batch.usage.push(u.clone()),
            }
        }
        let answer = match hub.exchange(&batch).await {
            Ok(answer) => answer,
            Err(error @ HubError::Unreachable { .. }) => {
                return Ok(Sent::Unreachable(error.to_string()));
            }
            Err(error @ HubError::Refused { .. }) => return Ok(Sent::Refused(error.to_string())),
        };
        let merged = account_records_of(&answer);
        match self.accounts().merge_from_hub(&self.org_id, &merged, now_ms()).await {
            Ok(_) => Ok(Sent::Done),
            Err(ah_local_db::Error::CloudAccountInvalid(invalid)) => Ok(Sent::Refused(format!(
                "the hub's answer is not storable: {invalid}"
            ))),
            Err(error) => Err(error.into()),
        }
    }

    /// One exchange of `records` with `hub`, merging the answer back.
    async fn send(
        &self,
        hub: &dyn RegistryHub,
        records: &[CloudSessionRecord],
    ) -> Result<Sent, RegistryError> {
        let batch = CloudSessionsExchange {
            records: records.to_vec(),
            ..CloudSessionsExchange::default()
        };
        let answer = match hub.exchange(&batch).await {
            Ok(answer) => answer,
            Err(error @ HubError::Unreachable { .. }) => {
                return Ok(Sent::Unreachable(error.to_string()));
            }
            Err(error @ HubError::Refused { .. }) => return Ok(Sent::Refused(error.to_string())),
        };
        match self.store().merge_from_hub(&self.org_id, &answer.records, now_ms()).await {
            Ok(_) => Ok(Sent::Done),
            // The hub's answer is read as untrusted: one that does not merge
            // leaves the rows unshared, to be sent again.
            Err(ah_local_db::Error::CloudSessionConflict(conflict)) => Ok(Sent::Refused(format!(
                "the hub's answer does not merge: {conflict}"
            ))),
            Err(ah_local_db::Error::CloudSessionInvalid(invalid)) => Ok(Sent::Refused(format!(
                "the hub's answer is not storable: {invalid}"
            ))),
            Err(error) => Err(error.into()),
        }
    }

    /// `list --registry`: the hub's records when a hub is configured and
    /// answers (after sending it the unshared records), the local table's
    /// otherwise, with its age.
    pub async fn list_registry(
        &self,
        filter: &CloudSessionFilter,
    ) -> Result<RegistryListing, RegistryError> {
        let hub_unavailable = match &self.hub {
            HubSetting::None => None,
            HubSetting::Unresolvable(reason) => Some(reason.clone()),
            HubSetting::Hub(hub) => {
                // The listing is a contact too: unshared records go first, so
                // the hub's answer includes them. A failure here only costs
                // the listing its freshness, never the command.
                let sharing = self.share_pending().await?;
                match hub.list(filter).await {
                    Ok(records) => {
                        if let Sharing::NotYetShared { reason } = &sharing {
                            tracing::warn!(%reason, "cloud registry: records not yet shared");
                        }
                        return Ok(RegistryListing {
                            view: RegistryView::Hub,
                            records,
                            local_age_ms: None,
                            hub_unavailable: None,
                        });
                    }
                    Err(error) => Some(error.to_string()),
                }
            }
        };
        let store = self.store();
        let records: Vec<CloudSessionRecord> = store
            .list(&self.org_id, filter)
            .await?
            .into_iter()
            .map(|stored| stored.record)
            .collect();
        let newest = store
            .list(&self.org_id, &CloudSessionFilter::default())
            .await?
            .iter()
            .map(|stored| stored.record.observed_at_ms)
            .max();
        Ok(RegistryListing {
            view: RegistryView::Local,
            records,
            local_age_ms: newest.map(|newest| (now_ms() - newest).max(0)),
            hub_unavailable,
        })
    }
}

/// The preflight records and usage readings of an exchange, as the store
/// takes them.
fn account_records_of(exchange: &CloudSessionsExchange) -> Vec<CloudAccountRecord> {
    exchange
        .preflights
        .iter()
        .cloned()
        .map(CloudAccountRecord::Preflight)
        .chain(exchange.usage.iter().cloned().map(CloudAccountRecord::Usage))
        .collect()
}
