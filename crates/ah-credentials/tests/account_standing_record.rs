// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ASC-T-5 (`specs/Account-Onboarding.md` § "`ah accounts disable` and
//! `ah accounts enable`", the standing record and § Synchronised; milestone
//! ASC2 of `milestones/2026-11-15-Account-Standing-Commands.milestones.org`):
//! an account's standing record set on device A reaches device B through the
//! account's vault object and reaches the hub's database; the later `since`
//! wins; an equal `since` keeps the non-active state; a device that cannot
//! reach the hub keeps its change and shares it at the next contact; a
//! registry written before the record existed reads as `active`.
//!
//! What is real: both devices' registries (`accounts.toml` on temp roots,
//! written and read by `ah_credentials::standing`), two enrolled devices of
//! one real vault (`ah_vault`, the second joined through an enrollment grant)
//! whose account object `acct_work_claude` is sealed and opened for real and
//! moved by the real sync client (`ah_vault_sync_client::VaultSyncClient`);
//! the vault model's real merge sites (`vault_account::account_with_standing`
//! when a device publishes, `vault_account::project` when it reads the
//! vault); the hub's real database store (`ah_local_db::AccountStandingStore`
//! on a SQLite file, reopened across a hub restart) and the real HTTP client
//! (`standing::HttpStandingHub`).
//!
//! # Mocks
//!
//! - **The hub's transport**: an in-process `axum` server on an ephemeral port
//!   stands in for the hub's HTTP front (`ah-rest-server`). Its vault routes are
//!   a blind in-memory object store with the relay's version rule (the pattern
//!   of `ah-vault-sync-client/tests/merge_hook.rs`); its standing route calls
//!   the hub's real store, exactly as the production handler
//!   (`ah_rest_server::handlers::account_standings`) does. Justification:
//!   `ah-rest-server` depends on this crate, so its router cannot be linked
//!   here, and the plan allows only this fake (the hub transport); the
//!   registry, the vault objects and the hub's rows are all real.
//!
//! The glue that seals and opens the account object (`publish`, `view`
//! below) is what `ah credentials push` / `sync` do around the same library
//! calls (`ah-cli`'s `vault_accounts::publish` and `refresh_view`), which
//! cannot be called from this crate either.

#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_credentials::standing::{
    AccountStanding, AccountStandingRecord, AccountStandingsExchange, HttpStandingHub, Sharing,
    StandingChange, StandingHub, StandingSource, StandingState, clear_standing, set_standing,
    share_standings, standing_of,
};
use ah_credentials::storage::{load_registry, save_registry};
use ah_credentials::test_utils::TestLog;
use ah_credentials::vault_account::{MergeStamp, VaultSnapshot, account_with_standing, project};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, RegistryVaultPayload};
use ah_local_db::{AccountStandingStore, Database, PoolConfig};
use ah_vault::{EnrollmentGrant, Vault, generate_device, new_enrollment_request};
use ah_vault_sync_client::{SyncDirection, VaultSyncClient, VaultSyncTransport};
use axum::{
    Json, Router,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use chrono::Utc;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const PASSPHRASE: &str = "standing-record-passphrase";
const NAME: &str = "work";
const AGENT: AgentSoftware = AgentSoftware::Claude;
const ACCOUNT_ID: &str = "claude:work";
const ORG: &str = "0";

/// The moments of the scenario (Unix ms).
const T1: i64 = 1_763_200_000_000;
const T2: i64 = T1 + 60_000;
const T3: i64 = T2 + 60_000;

/// `accounts.toml` as a release before the standing record wrote it: the
/// shape of `account_limits_registry_compat.rs`'s legacy fixture.
const LEGACY_ACCOUNTS_TOML: &str = r#"
[[accounts]]
name = "work"
agent = "Claude"
aliases = []
encrypted = false
created = "2026-06-18T00:00:00Z"
last_used = "2026-06-18T00:00:00Z"
status = "active"
credential_kind = "long-lived-issued-token"

[accounts.telemetry]
consecutive-failures = 0
"#;

// ---------------------------------------------------------------------------
// The hub (the only fake: its HTTP front)
// ---------------------------------------------------------------------------

/// The vault relay's blind object store: `(version, ciphertext)` per id.
#[derive(Clone, Default)]
struct Relay {
    objects: Arc<Mutex<BTreeMap<String, (i64, String)>>>,
}

async fn put_object(
    State(relay): State<Relay>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let ciphertext = body["ciphertext"].as_str().unwrap_or_default().to_string();
    let version = body["version"].as_i64().unwrap_or(0);
    let mut objects = relay.objects.lock().expect("lock");
    let next = objects.get(&id).map_or(0, |(version, _)| *version) + 1;
    if version != next {
        return (
            StatusCode::CONFLICT,
            Json(json!({"detail": "stale version"})),
        )
            .into_response();
    }
    objects.insert(id.clone(), (version, ciphertext));
    Json(json!({"objectId": id, "version": version})).into_response()
}

async fn get_object(State(relay): State<Relay>, UrlPath(id): UrlPath<String>) -> Response {
    match relay.objects.lock().expect("lock").get(&id) {
        Some((version, ciphertext)) => {
            Json(json!({"objectId": id, "version": version, "ciphertext": ciphertext}))
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn list_objects(State(relay): State<Relay>) -> Response {
    let objects: Vec<Value> = relay
        .objects
        .lock()
        .expect("lock")
        .iter()
        .map(|(id, (version, _))| json!({"objectId": id, "version": version}))
        .collect();
    Json(json!({"objects": objects})).into_response()
}

/// The hub's standing route over its real database store, as the
/// production handler serves it.
async fn exchange_standings(
    State(db): State<Arc<Database>>,
    Json(posted): Json<AccountStandingsExchange>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match AccountStandingStore::new(db.pool())
        .exchange(ORG, &posted.records, now_ms)
        .await
    {
        Ok(records) => Json(AccountStandingsExchange { records }).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (url, task)
}

async fn start_relay(relay: &Relay) -> String {
    let app = Router::new()
        .route("/api/v1/vault/objects", get(list_objects))
        .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
        .with_state(relay.clone());
    serve(app).await.0
}

/// The hub's standing route on a database opened (and migrated) at `path`.
async fn start_standing_hub(path: &Path) -> (String, tokio::task::JoinHandle<()>) {
    let db = Database::open_sqlite_path(path, &PoolConfig::default()).await.expect("hub db");
    let app = Router::new()
        .route("/api/v1/account-limits/standings", post(exchange_standings))
        .with_state(Arc::new(db));
    serve(app).await
}

/// A fresh client for the hub at `url` (a fresh connection pool, so a
/// stopped hub is not reached over a kept-alive connection).
fn hub_at(url: &str) -> HttpStandingHub {
    HttpStandingHub::new(
        &url::Url::parse(url).expect("url"),
        Some("ApiKey fixture".into()),
    )
    .expect("hub client")
}

/// A URL nothing listens on.
async fn unreachable_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener);
    url
}

/// The hub's record of the account, read back over its route.
async fn hub_record(hub: &HttpStandingHub) -> Option<AccountStanding> {
    let answer = hub.exchange(&AccountStandingsExchange::default()).await.expect("hub answers");
    answer
        .records
        .into_iter()
        .find(|record| record.account_id == ACCOUNT_ID)
        .map(|record| record.standing)
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

struct Device {
    _dir: tempfile::TempDir,
    config: CredentialsConfig,
    vault: Vault,
    id: String,
    client: VaultSyncClient,
}

fn config_at(credentials: &Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(credentials.to_path_buf()),
        ..CredentialsConfig::default()
    }
}

fn credentials_dir(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("credentials");
    std::fs::create_dir_all(&path).expect("credentials dir");
    path
}

impl Device {
    fn object_id() -> String {
        ah_vault::object_id(NAME, AGENT.cli_arg())
    }

    /// The account object this device's vault holds.
    fn entry(&mut self) -> RegistryVaultPayload {
        let object = self
            .vault
            .read_sealed_object(&Self::object_id())
            .expect("read")
            .expect("present");
        let plaintext = self.vault.open_sealed_object(&object).expect("open");
        RegistryVaultPayload::parse(&plaintext).expect("an account envelope")
    }

    /// What `push` does before uploading: the account entry takes the merge
    /// of its record and the registry's (`account_with_standing`). Returns
    /// whether a new version was sealed.
    async fn publish(&mut self) -> bool {
        let registry = load_registry(&self.config).await.expect("registry");
        let account = registry.find_account_by_name_and_agent(NAME, &AGENT).expect("listed");
        let stamp = MergeStamp {
            device: self.id.clone(),
            now: Utc::now(),
        };
        let entry = self.entry();
        let Some(next) = account_with_standing(&entry, account.standing.as_ref(), &stamp) else {
            return false;
        };
        self.vault
            .seal_registry_credential(NAME, AGENT.cli_arg(), &next.to_bytes().expect("bytes"))
            .expect("seal");
        true
    }

    /// What `pull` / `sync` do after installing objects: the registry as a
    /// view of the vault (`project`).
    async fn view(&mut self) {
        let snapshot = VaultSnapshot {
            accounts: vec![self.entry()],
            ..VaultSnapshot::default()
        };
        let mut registry = load_registry(&self.config).await.expect("registry");
        project(&mut registry, &snapshot, Some(&self.id), Utc::now());
        save_registry(&self.config, &registry).await.expect("save");
    }

    async fn sync(&mut self, direction: SyncDirection) {
        self.client.sync_once(&mut self.vault, direction).await.expect("sync");
    }

    async fn standing(&self) -> AccountStanding {
        let registry = load_registry(&self.config).await.expect("registry");
        standing_of(registry.find_account_by_name_and_agent(NAME, &AGENT).expect("listed"))
    }
}

/// Two devices of one vault: A creates it and records the account (as
/// `ah credentials add` seals it), B joins through an enrollment grant and
/// keeps a registry written before the standing record existed.
async fn two_devices(relay_url: &str) -> (Device, Device) {
    let dir_a = tempfile::tempdir().expect("tempdir");
    let credentials_a = credentials_dir(&dir_a);
    let mut vault_a = Vault::open(&credentials_a);
    vault_a.create_first_device(PASSPHRASE, "device-a").expect("first device");
    let id_a = vault_a.read_this_device().expect("device a").id;
    let config_a = config_at(&credentials_a);
    let mut registry_a = ah_credentials::types::AccountRegistry::new();
    let mut account = Account::new(NAME.to_string(), AGENT);
    account.credential_kind = Some(ah_credentials::CredentialKind::LongLivedIssuedToken);
    registry_a.add_account(account.clone());
    save_registry(&config_a, &registry_a).await.expect("save a");
    // A generated setup-token shape; not a secret.
    let envelope = RegistryVaultPayload::from_account(
        &account,
        json!({"CLAUDE_CODE_OAUTH_TOKEN": "fixture-not-a-token", "token_kind": "setup-token"}),
        None,
    );
    assert!(
        !envelope.is_rotating(),
        "a shareable login, sealed for every device"
    );
    vault_a
        .seal_registry_credential(NAME, AGENT.cli_arg(), &envelope.to_bytes().expect("bytes"))
        .expect("seal the account");

    let dir_b = tempfile::tempdir().expect("tempdir");
    let credentials_b = credentials_dir(&dir_b);
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = vault_a
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .expect("approve");
    let grant: EnrollmentGrant =
        serde_json::from_slice(&serde_json::to_vec(&grant).expect("ser")).expect("de");
    let mut vault_b = Vault::open(&credentials_b);
    vault_b.join_with_grant(generated, &grant, PASSPHRASE).expect("join");
    vault_b.unlock(PASSPHRASE).expect("unlock b");
    let id_b = vault_b.read_this_device().expect("device b").id;
    std::fs::write(credentials_b.join("accounts.toml"), LEGACY_ACCOUNTS_TOML).expect("legacy");

    let client = |bearer: &str| {
        VaultSyncClient::new(VaultSyncTransport::from_url(relay_url, bearer).expect("transport"))
    };
    (
        Device {
            _dir: dir_a,
            config: config_a,
            vault: vault_a,
            id: id_a,
            client: client("bearer-a"),
        },
        Device {
            _dir: dir_b,
            config: config_at(&credentials_b),
            vault: vault_b,
            id: id_b,
            client: client("bearer-b"),
        },
    )
}

fn operator(state: StandingState, detail: &str, actor: &str) -> StandingChange {
    StandingChange {
        state,
        detail: detail.to_string(),
        source: StandingSource::Operator,
        actor: actor.to_string(),
    }
}

fn shared(sharing: &Sharing) -> bool {
    matches!(sharing, Sharing::Shared { .. })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_standing_record_round_trips_through_sync_and_hub() {
    let log = TestLog::new("test_standing_record_round_trips_through_sync_and_hub");
    let hub_dir = tempfile::tempdir().expect("hub dir");
    let hub_db = hub_dir.path().join("hub.sqlite");
    let relay = Relay::default();
    let relay_url = start_relay(&relay).await;
    let (hub_url, hub_task) = start_standing_hub(&hub_db).await;
    let (mut a, mut b) = two_devices(&relay_url).await;
    a.sync(SyncDirection::Push).await;
    b.sync(SyncDirection::Pull).await;
    b.view().await;

    // An old registry without the field reads as active, with no source.
    let legacy = b.standing().await;
    log.append(format!("device B, legacy registry: {legacy:?}"));
    assert!(
        legacy.is_default(),
        "a registry written before the record reads as active"
    );
    assert_eq!(legacy.source, None);
    assert!(
        !std::fs::read_to_string(b.config.accounts_file().unwrap())
            .unwrap()
            .contains("standing"),
        "an account nobody disabled keeps its registry free of the record"
    );

    // 1. Device A records `payment_expired`; it reaches B through the vault
    //    object and the hub through its route.
    let written = set_standing(
        &a.config,
        NAME,
        AGENT,
        operator(
            StandingState::PaymentExpired,
            "card expired",
            "device-a/alice",
        ),
        T1,
    )
    .await
    .expect("set on A");
    assert!(written.changed);
    let expired = written.current.clone();
    assert!(a.publish().await, "the record changes the account object");
    assert_eq!(
        a.entry().account.standing.as_ref(),
        Some(&expired),
        "sealed in the vault object"
    );
    a.sync(SyncDirection::Push).await;
    let sharing = share_standings(&a.config, &hub_at(&hub_url)).await.expect("share A");
    log.append(format!("A shares payment_expired: {sharing:?}"));
    assert!(shared(&sharing));

    b.sync(SyncDirection::Pull).await;
    b.view().await;
    let on_b = b.standing().await;
    log.append(format!("device B after pull: {on_b:?}"));
    // Vacuity guard: B read a non-default record, the one A wrote, through
    // the vault object alone (B has not contacted the hub).
    assert!(!on_b.is_default(), "device B read a non-default record");
    assert_eq!(on_b, expired);
    assert_eq!(on_b.state, StandingState::PaymentExpired);
    assert_eq!(on_b.detail, "card expired");
    assert_eq!(on_b.since_ms, T1);
    assert_eq!(on_b.source, Some(StandingSource::Operator));
    assert_eq!(on_b.actor, "device-a/alice");
    assert_eq!(
        hub_record(&hub_at(&hub_url)).await,
        Some(expired.clone()),
        "the hub stores it"
    );

    // Idempotence: the same state and detail again changes nothing.
    let again = set_standing(
        &a.config,
        NAME,
        AGENT,
        operator(
            StandingState::PaymentExpired,
            "card expired",
            "device-a/alice",
        ),
        T2,
    )
    .await
    .expect("repeat");
    assert!(!again.changed);
    assert_eq!(again.current.since_ms, T1, "no new since");

    // 2. The later since wins: B enables at T2 while the hub is down. The
    //    change is applied on B and reported as not yet shared.
    let enabled = clear_standing(
        &b.config,
        NAME,
        AGENT,
        StandingSource::Operator,
        "device-b/bob".into(),
        T2,
    )
    .await
    .expect("enable on B");
    assert!(enabled.changed);
    hub_task.abort();
    let _ = hub_task.await;
    let down = share_standings(&b.config, &hub_at(&unreachable_url().await))
        .await
        .expect("share");
    log.append(format!("B shares while the hub is down: {down:?}"));
    assert!(
        matches!(down, Sharing::NotYetShared { .. }),
        "an unreachable hub is reported as not yet shared"
    );
    assert_eq!(
        b.standing().await.state,
        StandingState::Active,
        "kept on this device"
    );
    assert!(b.publish().await);
    b.sync(SyncDirection::Push).await;
    a.sync(SyncDirection::Pull).await;
    a.view().await;
    let on_a = a.standing().await;
    log.append(format!("device A after B's enable: {on_a:?}"));
    assert_eq!(
        on_a, enabled.current,
        "the later since wins over the earlier non-active one"
    );

    // The hub restarted on the same database still has A's record
    // (MAS-INV29: nothing but rows), and B's change reaches it at the next
    // contact.
    let (hub_url, _hub_task) = start_standing_hub(&hub_db).await;
    assert_eq!(
        hub_record(&hub_at(&hub_url)).await,
        Some(expired.clone()),
        "the record outlives the hub process"
    );
    let next = share_standings(&b.config, &hub_at(&hub_url)).await.expect("share again");
    log.append(format!("B at the next contact: {next:?}"));
    assert!(shared(&next));
    assert_eq!(
        hub_record(&hub_at(&hub_url)).await,
        Some(enabled.current.clone())
    );

    // 3. Equal since: an automatic source on A says `suspended` at T3 while
    //    B's operator forces `active` at the same millisecond.
    let suspended = set_standing(
        &a.config,
        NAME,
        AGENT,
        StandingChange {
            state: StandingState::Suspended,
            detail: "billing: subscription suspended".into(),
            source: StandingSource::Fault403,
            actor: String::new(),
        },
        T3,
    )
    .await
    .expect("suspended on A");
    assert_eq!(suspended.current.since_ms, T3);
    assert!(a.publish().await);
    a.sync(SyncDirection::Push).await;
    assert!(shared(
        &share_standings(&a.config, &hub_at(&hub_url)).await.expect("share A")
    ));

    let forced = set_standing(
        &b.config,
        NAME,
        AGENT,
        operator(
            StandingState::Active,
            "forced over suspended",
            "device-b/bob",
        ),
        T3,
    )
    .await
    .expect("forced on B");
    assert_eq!(forced.current.since_ms, T3, "the same millisecond");
    assert!(forced.current.is_active());
    // Through the vault: B pulls A's object; publishing leaves it as it is,
    // and B's view keeps the non-active state.
    b.sync(SyncDirection::Pull).await;
    assert!(
        !b.publish().await,
        "an equal-since active does not replace suspended"
    );
    assert_eq!(b.entry().standing(), suspended.current);
    b.view().await;
    let tie_b = b.standing().await;
    log.append(format!("device B after the equal-since pull: {tie_b:?}"));
    assert_eq!(
        tie_b, suspended.current,
        "equal since keeps the non-active state"
    );
    // Through the hub: an equal-since active record does not replace it.
    let posted = AccountStandingsExchange {
        records: vec![AccountStandingRecord {
            account_id: ACCOUNT_ID.to_string(),
            standing: forced.current.clone(),
        }],
    };
    let answer = hub_at(&hub_url).exchange(&posted).await.expect("hub answers");
    let at_hub = answer.records.iter().find(|record| record.account_id == ACCOUNT_ID);
    log.append(format!("hub after the equal-since post: {at_hub:?}"));
    assert_eq!(
        at_hub.map(|record| &record.standing),
        Some(&suspended.current)
    );
    // Every copy agrees: A, B and the hub.
    assert_eq!(a.standing().await, suspended.current);
    log.append("all copies agree");
}
