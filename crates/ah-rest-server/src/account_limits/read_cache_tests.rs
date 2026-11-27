// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account-limits read cache (production hotfix): a real server over a
//! real SQLite file, a second connection as the "proxy process" writing the
//! file behind the server's back, and the server's own handle writing as
//! this process does.

use std::sync::Arc;
use std::time::Duration;

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_api_contract::AccountLimitsList;

use super::*;
use crate::data_auth::UiCredentialKind;

const ACCOUNT: &str = "claude:work-a";
const OTHER_ORG: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

struct Running {
    state: AppState,
    base: String,
    token: String,
    /// The "proxy process": its own connection to the server's file.
    proxy_db: Database,
    _temp: tempfile::TempDir,
}

/// A server with no credential registry, so it lists every account the
/// store holds rows for.
async fn start() -> Running {
    let temp = tempfile::tempdir().expect("tempdir");
    let database_path = temp.path().join("daemon.sqlite");
    let config = crate::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: database_path.to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..crate::ServerConfig::default()
    };
    let deps = crate::dependencies::DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let proxy_db = Database::open_sqlite_path(&database_path, &PoolConfig::default())
        .await
        .expect("the proxy's connection");
    let token = state.ui_auth.mint(UiCredentialKind::GuiToken).expect("a GUI token");
    let server = crate::Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !http
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server is healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Running {
        state,
        base,
        token,
        proxy_db,
        _temp: temp,
    }
}

fn observation(org_used_percent: f64, at_ms: i64) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: ACCOUNT.to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(org_used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(at_ms + 3_600_000),
            window_seconds: Some(18_000),
            observed_at_ms: at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: None,
            device_id: "device-a".to_string(),
            observation_id: ObservationId::generate(at_ms),
        },
        observed_at_raw_ms: at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// Write a five-hour reading of `used_percent` through `store`.
async fn record(store: &AccountLimitStore<'_>, org_id: &str, used_percent: f64) {
    let at = now_ms();
    store
        .record_observation(org_id, &observation(used_percent, at), None, at)
        .await
        .expect("record a reading");
}

impl Running {
    async fn list(&self) -> AccountLimitsList {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/account-limits", self.base))
            .header("authorization", format!("AhUiToken {}", self.token))
            .send()
            .await
            .expect("the list");
        assert!(response.status().is_success(), "{}", response.status());
        response.json().await.expect("an AccountLimitsList")
    }

    fn cache(&self) -> Arc<AccountLimitsReadCache> {
        AccountLimitsReadCache::of(&self.state)
    }
}

/// The five-hour used percent `list` shows for [`ACCOUNT`].
fn five_hour_used(list: &AccountLimitsList) -> Option<f64> {
    list.accounts
        .iter()
        .find(|account| account.account_id == ACCOUNT)?
        .windows
        .iter()
        .find(|window| window.window_kind == "rolling_5h")?
        .used_percent
}

/// Whether `accounts` holds [`ACCOUNT`]'s five-hour reading of
/// `used_percent`, as the store read it (the rows' fields are the handler's
/// own; their debug form names the values).
fn holds_reading(accounts: &BTreeMap<String, AccountRows>, used_percent: f64) -> bool {
    accounts.get(ACCOUNT).is_some_and(|rows| {
        format!("{rows:?}").contains(&format!("used_percent: Some({used_percent:?})"))
    })
}

/// (1) A storm of reads for one organization costs one store read: the
/// concurrent misses wait on the one read in flight. And the revert check:
/// with the cache off, each request reads the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hundred_concurrent_reads_of_one_organization_read_the_store_once() {
    let running = Arc::new(start().await);
    record(
        &AccountLimitStore::new(running.proxy_db.pool()),
        DEFAULT_TENANT_ID,
        20.0,
    )
    .await;
    for (on, expected) in [(true, 1_u64), (false, 100)] {
        set_enabled(on);
        // A fresh window: no entry is warm.
        tokio::time::sleep(ACCOUNT_LIMITS_READ_TTL + Duration::from_millis(100)).await;
        let before = running.cache().store_reads();
        let lists = futures::future::join_all((0..100).map(|_| {
            let running = Arc::clone(&running);
            async move { running.list().await }
        }))
        .await;
        let reads = running.cache().store_reads() - before;
        assert!(
            lists.iter().all(|list| five_hour_used(list) == Some(20.0)),
            "every answer is the stored one"
        );
        assert_eq!(reads, expected, "cache on: {on}");
    }
    set_enabled(true);
}

/// (2) A write this process announces is seen by the next read, within the
/// TTL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_of_this_process_is_seen_by_the_next_read() {
    let running = start().await;
    record(
        &AccountLimitStore::new(running.proxy_db.pool()),
        DEFAULT_TENANT_ID,
        20.0,
    )
    .await;
    assert_eq!(five_hour_used(&running.list().await), Some(20.0));
    record(
        &AccountLimitStore::for_database(&running.state.db),
        DEFAULT_TENANT_ID,
        55.0,
    )
    .await;
    assert_eq!(
        five_hour_used(&running.list().await),
        Some(55.0),
        "the announced write is seen at once"
    );
}

/// (3) Another process's write (nobody announces it) is seen once the TTL
/// has passed, and not served stale beyond it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_processs_write_is_seen_after_the_ttl() {
    let running = start().await;
    let proxy = AccountLimitStore::new(running.proxy_db.pool());
    record(&proxy, DEFAULT_TENANT_ID, 20.0).await;
    assert_eq!(five_hour_used(&running.list().await), Some(20.0));
    record(&proxy, DEFAULT_TENANT_ID, 77.0).await;
    tokio::time::sleep(ACCOUNT_LIMITS_READ_TTL + Duration::from_millis(200)).await;
    assert_eq!(
        five_hour_used(&running.list().await),
        Some(77.0),
        "within the TTL, an unannounced write is seen"
    );
}

/// (4) Two organizations never share an answer, and a write announced for
/// one leaves the other's entry alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_organizations_never_share_an_answer() {
    let running = start().await;
    let proxy = AccountLimitStore::new(running.proxy_db.pool());
    record(&proxy, DEFAULT_TENANT_ID, 20.0).await;
    record(&proxy, OTHER_ORG, 90.0).await;
    let cache = running.cache();
    let ours = cache.accounts(&running.state, DEFAULT_TENANT_ID).await.expect("ours");
    let theirs = cache.accounts(&running.state, OTHER_ORG).await.expect("theirs");
    assert!(
        holds_reading(&ours, 20.0) && !holds_reading(&ours, 90.0),
        "ours: {ours:?}"
    );
    assert!(
        holds_reading(&theirs, 90.0) && !holds_reading(&theirs, 20.0),
        "theirs"
    );
    let before = cache.store_reads();
    record(
        &AccountLimitStore::for_database(&running.state.db),
        OTHER_ORG,
        95.0,
    )
    .await;
    let ours = cache.accounts(&running.state, DEFAULT_TENANT_ID).await.expect("ours");
    let theirs = cache.accounts(&running.state, OTHER_ORG).await.expect("theirs");
    assert!(holds_reading(&ours, 20.0), "ours from memory");
    assert!(holds_reading(&theirs, 95.0), "theirs read again");
    assert_eq!(
        cache.store_reads() - before,
        1,
        "only the written organization is read"
    );
}

/// The cache keeps at most its bound of organizations.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cache_keeps_at_most_its_bound_of_organizations() {
    let running = start().await;
    let cache = running.cache();
    for index in 0..ACCOUNT_LIMITS_READ_CACHE_ORGS + 10 {
        let org = format!("00000000-0000-0000-0000-{index:012}");
        cache.accounts(&running.state, &org).await.expect("an organization");
    }
    assert!(cache.lock().orgs.len() <= ACCOUNT_LIMITS_READ_CACHE_ORGS);
}
