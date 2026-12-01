// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device side of the cloud-session registry, `ah_cli::cloud::registry`
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)",
//! "Reaching the hub"; milestone CLD-M2 of
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org`, test
//! `registry_falls_back_to_local_when_hub_unreachable`).
//!
//! The hub is a real `ah-rest-server` served in-process on loopback with
//! SQLite and an operator API key, cataloged in a temporary user
//! configuration as `[servers.hub]` and named by `cloud.registry-server`, so
//! the production transport (`RestRegistryHub` over
//! `crate::server_access::resolve_server_access` and the REST client) and the
//! production routes and table are the ones exercised. A hub that cannot be
//! reached is the same catalog entry pointed at a closed loopback port
//! (`127.0.0.1:9`). The local table is a real SQLite file in a temporary
//! directory.
//!
//! # Mocks
//!
//! None. No cloud API is contacted: the records are invented fixtures.

#![allow(clippy::disallowed_methods)] // The failure log prints its path.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_cli::cloud::registry::{
    Registry, RegistryHub, RegistryView, RestRegistryHub, Sharing, configured_registry_server,
};
use ah_cli::server_access::ServerAccessContext;
use ah_cli::server_catalog::CatalogRead;
use ah_domain_types::cloud_session::{
    CloudSessionFilter, CloudSessionRecord, CloudSessionState, CloudSessionsExchange,
};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

const API_KEY: &str = "cld-m2-invented-hub-key-device";

/// A retained per-test log; its path and size are printed when the test
/// fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!(
            "cloud-registry-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_millis()
        ));
        let file = std::fs::File::create(&path).expect("create log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("append log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The real hub, in-process on loopback.
struct Hub {
    base: String,
    serve: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

impl Hub {
    async fn start() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            api_key: Some(API_KEY.to_string()),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
        let (state, _aborts) = deps.into_state_with_abort_handles();
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let http = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !http
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the hub did not start"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            base,
            serve,
            _temp: temp,
        }
    }

    /// The hub's record of `session_id`, read over HTTP.
    async fn record(&self, session_id: &str) -> Option<CloudSessionRecord> {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/cloud-sessions/{session_id}", self.base))
            .header("Authorization", format!("ApiKey {API_KEY}"))
            .send()
            .await
            .expect("reach the hub");
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return None;
        }
        assert!(response.status().is_success(), "{}", response.status());
        Some(response.json().await.expect("the hub's record"))
    }

    /// Post `records` to the hub directly, as another device would.
    async fn post(&self, records: Vec<CloudSessionRecord>) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/cloud-sessions", self.base))
            .header("Authorization", format!("ApiKey {API_KEY}"))
            .json(&CloudSessionsExchange {
                records,
                ..CloudSessionsExchange::default()
            })
            .send()
            .await
            .expect("reach the hub");
        assert!(response.status().is_success(), "{}", response.status());
    }
}

/// A user configuration cataloging `[servers.hub]` at `url` and naming it
/// the registry server.
fn write_user_config(path: &Path, url: &str) {
    std::fs::write(
        path,
        format!(
            "[servers.hub]\nurl = \"{url}\"\nauth_mode = \"api_key\"\napi_key = \"{API_KEY}\"\n\n\
             [cloud]\nregistry-server = \"hub\"\n"
        ),
    )
    .expect("write the user configuration");
}

/// The production hub transport for the configured server.
fn configured_hub(user_config_path: &Path) -> Arc<dyn RegistryHub> {
    let context = ServerAccessContext {
        user_config_path: user_config_path.to_path_buf(),
        credentials_dir: None,
        // Never move the inline key into the host's key store.
        catalog_read: CatalogRead::ReadOnly,
    };
    let server = configured_registry_server(user_config_path)
        .expect("read the configuration")
        .expect("a registry server is configured");
    Arc::new(RestRegistryHub::resolve(&server, &context).expect("resolve the hub"))
}

fn record(session_id: &str, seq: i64) -> CloudSessionRecord {
    CloudSessionRecord {
        session_id: session_id.to_string(),
        url: format!("https://claude.ai/code/{session_id}"),
        account: "work".to_string(),
        repo: "org/app".to_string(),
        batch_id: "batch-1".to_string(),
        state: CloudSessionState::Running,
        worker_status: "running".to_string(),
        last_event_seq: Some(seq),
        observed_at_ms: chrono::Utc::now().timestamp_millis(),
        ..CloudSessionRecord::default()
    }
}

/// Milestone CLD-M2: with the hub unreachable a write succeeds locally,
/// leaves the record unshared, and `list --registry` answers the local view
/// with its age; once the hub is reachable again the next write sends the
/// unshared record too, the hub holds both, and the listing reads the hub.
#[tokio::test]
async fn registry_falls_back_to_local_when_hub_unreachable() {
    let mut log = TestLog::new("falls-back-to-local");
    let temp = tempfile::tempdir().expect("tempdir");
    let db_path = temp.path().join("state.db");
    let user_config = temp.path().join("config.toml");

    // No key: local only.
    std::fs::write(&user_config, "[cloud]\nregistry-server = \"\"\n").expect("write config");
    assert_eq!(
        configured_registry_server(&user_config).expect("read"),
        None
    );

    // The hub cannot be reached.
    write_user_config(&user_config, "http://127.0.0.1:9");
    let registry = Registry::open(&db_path, Some(configured_hub(&user_config)))
        .await
        .expect("open");
    let first = record("session_01offline", 3);
    let started = std::time::Instant::now();
    let write = registry.record(&first).await.expect("the local write succeeds");
    log.line(format!(
        "offline write: {write:?} in {:?}",
        started.elapsed()
    ));
    assert_eq!(write.record, first, "stored locally");
    assert!(
        matches!(&write.sharing, Sharing::NotYetShared { reason } if reason.contains("hub")),
        "{:?}",
        write.sharing
    );
    assert!(
        !format!("{:?}", write.sharing).contains(API_KEY),
        "no credential in the reason"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "bounded by the hub timeout"
    );
    assert_eq!(
        registry.unshared().await.expect("unshared"),
        vec![first.clone()]
    );

    let listing = registry.list_registry(&CloudSessionFilter::default()).await.expect("list");
    log.line(format!("offline listing: {listing:?}"));
    assert_eq!(listing.view, RegistryView::Local);
    assert_eq!(listing.records, vec![first.clone()]);
    let age = listing.local_age_ms.expect("the local view carries its age");
    assert!((0..600_000).contains(&age), "{age}");
    assert!(listing.hub_unavailable.is_some());
    let json = serde_json::to_value(&listing).expect("json");
    assert_eq!(json["view"], "local");
    assert!(json["local_age_ms"].is_i64());
    drop(registry);

    // The hub is reachable again: the next write sends the unshared record.
    let hub = Hub::start().await;
    assert_eq!(
        hub.record("session_01offline").await,
        None,
        "the hub has nothing yet"
    );
    write_user_config(&user_config, &hub.base);
    let registry = Registry::open(&db_path, Some(configured_hub(&user_config)))
        .await
        .expect("reopen");
    let mut second = record("session_02online", 1);
    second.branches = vec!["claude/feature".to_string()];
    let write = registry.record(&second).await.expect("write");
    log.line(format!("online write: {write:?}"));
    assert_eq!(write.sharing, Sharing::Shared);
    assert_eq!(write.record, second);
    assert!(
        registry.unshared().await.expect("unshared").is_empty(),
        "every record shared"
    );
    assert_eq!(
        hub.record("session_01offline").await,
        Some(first.clone()),
        "resent"
    );
    assert_eq!(hub.record("session_02online").await, Some(second.clone()));

    // A record that only the hub knows more of: the listing reads the hub.
    let listing = registry.list_registry(&CloudSessionFilter::default()).await.expect("list");
    log.line(format!("online listing: {listing:?}"));
    assert_eq!(listing.view, RegistryView::Hub);
    assert_eq!(listing.local_age_ms, None);
    assert_eq!(listing.records, vec![first, second]);
    assert_eq!(serde_json::to_value(&listing).expect("json")["view"], "hub");
}

/// Spec § Registry, "Reaching the hub": a batch the hub refuses (`400`) is
/// resent one record at a time, so the record that conflicts with the hub's
/// copy stays unshared, with a reason naming it and the field, while the
/// others reach the hub.
#[tokio::test]
async fn registry_resends_one_record_at_a_time_after_a_refused_batch() {
    let mut log = TestLog::new("per-record-retry");
    let temp = tempfile::tempdir().expect("tempdir");
    let db_path = temp.path().join("state.db");
    let user_config = temp.path().join("config.toml");

    // Two records written while the hub cannot be reached.
    write_user_config(&user_config, "http://127.0.0.1:9");
    let registry = Registry::open(&db_path, Some(configured_hub(&user_config)))
        .await
        .expect("open");
    let good = record("session_08good", 1);
    let conflicting = record("session_09conflict", 1);
    for written in [&good, &conflicting] {
        let write = registry.record(written).await.expect("local write");
        assert!(matches!(write.sharing, Sharing::NotYetShared { .. }));
    }
    drop(registry);

    // Meanwhile another device told the hub a different repository for one.
    let hub = Hub::start().await;
    hub.post(vec![CloudSessionRecord {
        repo: "org/other".to_string(),
        ..record("session_09conflict", 2)
    }])
    .await;

    write_user_config(&user_config, &hub.base);
    let registry = Registry::open(&db_path, Some(configured_hub(&user_config)))
        .await
        .expect("reopen");
    let sharing = registry.share_pending().await.expect("share");
    log.line(format!("sharing: {sharing:?}"));
    match &sharing {
        Sharing::NotYetShared { reason } => {
            assert!(reason.contains("session_09conflict"), "{reason}");
            assert!(reason.contains("repo"), "{reason}");
        }
        other => panic!("the refused record was not reported: {other:?}"),
    }
    assert_eq!(hub.record("session_08good").await, Some(good));
    assert_eq!(
        registry.unshared().await.expect("unshared"),
        vec![conflicting],
        "only the refused record stays unshared"
    );
    assert_eq!(
        hub.record("session_09conflict").await.map(|record| record.repo),
        Some("org/other".to_string()),
        "the hub's copy is unchanged"
    );
}

/// Spec § Registry, "Reaching the hub": `cloud.registry-server` names a
/// catalog entry; a value that cannot be resolved (here a URL, then an
/// unknown entry) does not fail the command: the record is stored locally
/// and left unshared with the reason.
#[tokio::test]
async fn registry_with_an_unresolvable_server_stays_local_and_unshared() {
    let mut log = TestLog::new("unresolvable-server");
    let temp = tempfile::tempdir().expect("tempdir");
    let db_path = temp.path().join("state.db");
    let user_config = temp.path().join("config.toml");
    let context = ServerAccessContext {
        user_config_path: user_config.clone(),
        credentials_dir: None,
        catalog_read: CatalogRead::ReadOnly,
    };
    for (value, expected) in [
        ("http://127.0.0.1:9", "not a URL"),
        ("no-such-entry", "no-such-entry"),
    ] {
        std::fs::write(
            &user_config,
            format!("[cloud]\nregistry-server = \"{value}\"\n"),
        )
        .expect("write config");
        let registry = Registry::open_configured(&db_path, &context).await.expect("open");
        let written = record("session_10local", 1);
        let write = registry.record(&written).await.expect("the local write succeeds");
        log.line(format!("{value}: {write:?}"));
        match &write.sharing {
            Sharing::NotYetShared { reason } => assert!(reason.contains(expected), "{reason}"),
            other => panic!("{value}: not reported as unshared: {other:?}"),
        }
        assert_eq!(
            registry.get_local("session_10local").await.expect("get"),
            Some(written)
        );
        let listing = registry.list_registry(&CloudSessionFilter::default()).await.expect("list");
        assert_eq!(listing.view, RegistryView::Local);
        assert!(listing.hub_unavailable.is_some());
    }
}
