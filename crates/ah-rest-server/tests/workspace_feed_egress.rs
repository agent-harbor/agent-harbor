// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The workspace feed's multi-tenant sweep fetches only from globally
//! routable addresses, unless the operator allow-lists a host or network
//! (`specs/Hosted-Tenant-Isolation.md` § "The server's network position";
//! `specs/Coordinator-Agent.md` § "What it is fed"). A tenant's repository
//! URL must not make the server fetch from its own network position:
//! loopback, the private network, link-local and the cloud metadata address.
//!
//! Real Git end to end: bare repositories served over HTTP by Git's own
//! smart-HTTP CGI behind the small front in `common/git_http_server.rs`,
//! which listens on loopback — exactly the kind of internal, anonymous Git
//! server a hostile tenant would point the sweep at. Each test records which
//! server saw which requests, so "refused" means no request reached the
//! refused server, not merely that the sweep reported an error.
//!
//! # Mocks
//!
//! * The HTTP front is the same minimal server the credentials tests use (see
//!   its module documentation); past it, Git's own `http-backend` serves.
//! * Two tests resolve host names through a fixed table
//!   ([`TableResolver`], handed to the resolver seam of the repository state
//!   fetcher the producer consumes, `Egress::with_resolver`) instead of the
//!   system resolver: DNS
//!   rebinding is a name whose answer changes between the check and the
//!   connection, which the system resolver cannot be made to do, and a name
//!   that is allow-listed by name needs an answer the host's resolver does
//!   not have. Git and libcurl still resolve with the system resolver; the
//!   rebinding test relies on exactly that difference.
//!
//! Unix only, like the credentials tests (the multi-tenant server this guards
//! runs on Linux). The rebinding test needs a second loopback address,
//! `127.0.0.2`, which Linux routes to `lo` without configuration, so it is
//! Linux only.
#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/feed_fetcher.rs"]
mod feed_fetcher;
#[path = "common/git_http_server.rs"]
mod git_http_server;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_local_db::{Database, PoolConfig, WorkspaceFeedStore};
use ah_rest_server::outbound_address::{HostResolver, OutboundAllowList};
use ah_rest_server::workspace_feed::{CommitProducer, TrackedRepository};
use failure_log::FailureLog;
use feed_fetcher::FeedFetcher;
use git_http_server::{GitHttpServer, ServerOptions, bare_repository};
// Only the Linux-gated sandbox cell pushes a commit; ungated, the import is
// unused on macOS and `-D warnings` fails the test build there.
#[cfg(target_os = "linux")]
use git_http_server::push_commit;

const ORG: &str = "00000000-0000-0000-0000-000000000000";

fn workspace_uid() -> String {
    format!(
        "ws_{}",
        uuid::Uuid::new_v4().simple().to_string().to_uppercase()
    )
}

fn tracked(workspace: &str, repository: &str, url: String) -> TrackedRepository {
    TrackedRepository {
        org_id: ORG.to_string(),
        workspace_uid: workspace.to_string(),
        repository: repository.to_string(),
        url,
        branches: vec!["main".to_string()],
    }
}

async fn open_db(dir: &Path) -> Arc<Database> {
    Arc::new(
        Database::open_sqlite_path(&dir.join("feed.sqlite"), &PoolConfig::default())
            .await
            .expect("open SQLite"),
    )
}

/// Served repositories under `<dir>/<label>`: `public.git` with one commit.
/// Answers the root and the commit.
fn served(dir: &Path, label: &str) -> (std::path::PathBuf, String) {
    let root = dir.join(label).join("served");
    let scratch = dir.join(label).join("scratch");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&scratch).expect("scratch");
    let tip = bare_repository(&root, &scratch, "public");
    (root, tip)
}

fn allow(entries: &[&str]) -> OutboundAllowList {
    OutboundAllowList::parse(entries).expect("allow-list")
}

/// A multi-tenant producer with `allow` as its operator allow-list.
fn hosted(db: &Arc<Database>, cache: &Path, allow: OutboundAllowList) -> CommitProducer {
    hosted_with(db, cache, allow, None)
}

/// [`hosted`], resolving repository hosts through `resolver` when given.
fn hosted_with(
    db: &Arc<Database>,
    cache: &Path,
    allow: OutboundAllowList,
    resolver: Option<Arc<dyn HostResolver>>,
) -> CommitProducer {
    let mut fetcher = FeedFetcher::new(db, cache).network_only().allow(allow);
    if let Some(resolver) = resolver {
        fetcher = fetcher.resolver(resolver);
    }
    CommitProducer::new(db.clone(), fetcher.build())
}

/// A resolver answering from a fixed table, counting its lookups (see
/// "Mocks" in the module documentation).
struct TableResolver {
    table: BTreeMap<String, Vec<IpAddr>>,
    lookups: AtomicUsize,
}

impl TableResolver {
    fn new(entries: &[(&str, &str)]) -> Arc<Self> {
        let mut table: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
        for (host, address) in entries {
            table
                .entry((*host).to_string())
                .or_default()
                .push(address.parse().expect("address"));
        }
        Arc::new(Self {
            table,
            lookups: AtomicUsize::new(0),
        })
    }
}

impl HostResolver for TableResolver {
    fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        self.table.get(host).cloned().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, format!("no entry for {host}"))
        })
    }
}

/// A multi-tenant sweep refuses a repository on a loopback address, with the
/// reason (the address, its class and the configuration key that would
/// allow it), sends it no request and records nothing. The single-tenant
/// control fetches the same repository: the server is reachable, the policy
/// is what refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_multi_tenant_sweep_refuses_a_loopback_repository_by_default() {
    let mut log = FailureLog::new("workspace-feed", "egress_loopback_refused");
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, tip) = served(dir.path(), "internal");
    let server = GitHttpServer::start(&root, ServerOptions::default()).expect("bind");
    let db = open_db(dir.path()).await;
    let store = WorkspaceFeedStore::new(db.pool());
    let workspace = workspace_uid();
    let internal = tracked(&workspace, "internal", server.url("public"));

    let cache = tempfile::tempdir().expect("cache");
    let reports = hosted(&db, cache.path(), OutboundAllowList::none())
        .sweep(std::slice::from_ref(&internal))
        .await;
    let requests = server.take_requests();
    log.record(format_args!("{reports:#?}\nrequests: {requests:#?}"));
    let error = reports[0].outcome.as_ref().expect_err("a loopback repository is refused");
    let message = format!("{error:#}");
    for expected in [
        "repository internal is unreachable",
        "globally routable",
        "resolves to 127.0.0.1 (loopback address)",
        "workspace-feed.fetch-allow",
    ] {
        assert!(
            message.contains(expected),
            "{expected:?} missing: {message}"
        );
    }
    assert!(
        requests.is_empty(),
        "the refused server was reached: {requests:?}"
    );
    assert!(!store.is_baselined(ORG, &workspace, "internal").await.unwrap());

    // Control: a single-tenant server fetches its operator's loopback forge.
    let local_cache = tempfile::tempdir().expect("cache");
    let local = CommitProducer::new(
        db.clone(),
        FeedFetcher::new(&db, local_cache.path()).build(),
    );
    let reports = local.sweep(std::slice::from_ref(&internal)).await;
    log.record(format_args!("single-tenant: {reports:#?}"));
    assert!(
        reports[0].outcome.as_ref().is_ok_and(|sweep| sweep.baselined),
        "{:?}",
        reports[0].outcome
    );
    assert_eq!(
        store.ref_tips(ORG, &workspace, "internal").await.unwrap().get("main"),
        Some(&tip)
    );
}

/// The operator's allow-list lets a multi-tenant sweep fetch from a
/// non-global address: a single address and a CIDR network that contains it
/// both admit the loopback repository; a network that does not contain it
/// does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allow_listing_the_address_lets_the_multi_tenant_sweep_fetch_it() {
    let mut log = FailureLog::new("workspace-feed", "egress_allow_listed");
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, tip) = served(dir.path(), "internal");
    let server = GitHttpServer::start(&root, ServerOptions::default()).expect("bind");
    let db = open_db(dir.path()).await;
    let store = WorkspaceFeedStore::new(db.pool());

    for (entries, admitted) in [
        (&["127.0.0.1"][..], true),
        (&["127.0.0.0/8"][..], true),
        (&["10.0.0.0/8", "127.0.0.2"][..], false),
    ] {
        let workspace = workspace_uid();
        let internal = tracked(&workspace, "internal", server.url("public"));
        let cache = tempfile::tempdir().expect("cache");
        let reports = hosted(&db, cache.path(), allow(entries))
            .sweep(std::slice::from_ref(&internal))
            .await;
        let requests = server.take_requests();
        log.record(format_args!(
            "{entries:?}: {reports:#?}\nrequests: {requests:?}"
        ));
        if admitted {
            assert!(
                reports[0].outcome.as_ref().is_ok_and(|sweep| sweep.baselined),
                "{entries:?}: {:?}",
                reports[0].outcome
            );
            assert_eq!(
                store.ref_tips(ORG, &workspace, "internal").await.unwrap().get("main"),
                Some(&tip),
                "{entries:?}"
            );
            assert!(!requests.is_empty());
        } else {
            let error = reports[0].outcome.as_ref().expect_err("not allow-listed");
            assert!(
                format!("{error:#}").contains("loopback address"),
                "{error:#}"
            );
            assert!(requests.is_empty(), "{entries:?}: {requests:?}");
        }
    }
}

/// A host name is vetted by the addresses it resolves to: `localhost`, which
/// the system resolver answers with loopback, is refused like `127.0.0.1`
/// (no request reaches the server). Allow-listing the name itself admits it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_name_resolving_to_loopback_is_refused() {
    let mut log = FailureLog::new("workspace-feed", "egress_name_to_loopback");
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, tip) = served(dir.path(), "internal");
    let server = GitHttpServer::start(&root, ServerOptions::default()).expect("bind");
    let db = open_db(dir.path()).await;
    let store = WorkspaceFeedStore::new(db.pool());
    let workspace = workspace_uid();
    let by_name = tracked(
        &workspace,
        "internal",
        format!("http://localhost:{}/public.git", server.port),
    );

    let cache = tempfile::tempdir().expect("cache");
    let reports = hosted(&db, cache.path(), OutboundAllowList::none())
        .sweep(std::slice::from_ref(&by_name))
        .await;
    let requests = server.take_requests();
    log.record(format_args!("{reports:#?}\nrequests: {requests:#?}"));
    let error = reports[0].outcome.as_ref().expect_err("localhost is refused");
    let message = format!("{error:#}");
    assert!(
        message.contains("host localhost resolves to") && message.contains("loopback address"),
        "{message}"
    );
    assert!(
        requests.is_empty(),
        "the refused server was reached: {requests:?}"
    );
    assert!(!store.is_baselined(ORG, &workspace, "internal").await.unwrap());

    // Allow-listed by name, the same host is fetched.
    let cache = tempfile::tempdir().expect("cache");
    let reports = hosted(&db, cache.path(), allow(&["localhost"]))
        .sweep(std::slice::from_ref(&by_name))
        .await;
    log.record(format_args!("allow-listed by name: {reports:#?}"));
    assert!(
        reports[0].outcome.as_ref().is_ok_and(|sweep| sweep.baselined),
        "{:?}",
        reports[0].outcome
    );
    assert_eq!(
        store.ref_tips(ORG, &workspace, "internal").await.unwrap().get("main"),
        Some(&tip)
    );
}

/// DNS rebinding cannot reach a refused address: the sweep resolves the host
/// once, vets that answer, and pins Git's connection to it.
///
/// `localhost` is staged to answer differently at the check and at the
/// connection: the producer's resolver answers `127.0.0.2` (allow-listed,
/// where the expected repository is served), while the system resolver Git
/// and libcurl would use answers `127.0.0.1` (not allow-listed, where a
/// different "internal" repository is served on the same port). The sweep
/// records the allow-listed repository's tip, the refused server sees no
/// request, and the name was resolved once. Without the pin, Git would
/// resolve `localhost` itself and fetch the internal repository.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fetch_is_pinned_to_the_vetted_addresses() {
    let mut log = FailureLog::new("workspace-feed", "egress_rebinding");
    let dir = tempfile::tempdir().expect("tempdir");
    let (allowed_root, allowed_tip) = served(dir.path(), "allowed");
    let (internal_root, _) = served(dir.path(), "internal");
    // One more commit, so the two servers' tips differ.
    let internal_tip = push_commit(
        &internal_root,
        &dir.path().join("internal").join("scratch"),
        "public",
        "internal.md",
    );
    assert_ne!(allowed_tip, internal_tip);
    // The same port on both addresses, so only the address tells them apart.
    let (allowed, internal) = (0..20)
        .find_map(|_| {
            let allowed = GitHttpServer::start(
                &allowed_root,
                ServerOptions {
                    ip: "127.0.0.2".parse().unwrap(),
                    ..ServerOptions::default()
                },
            )
            .expect("bind 127.0.0.2");
            let internal = GitHttpServer::start(
                &internal_root,
                ServerOptions {
                    port: allowed.port,
                    ..ServerOptions::default()
                },
            )
            .ok()?;
            Some((allowed, internal))
        })
        .expect("a port free on both loopback addresses");
    let db = open_db(dir.path()).await;
    let store = WorkspaceFeedStore::new(db.pool());
    let workspace = workspace_uid();
    let rebinding = tracked(
        &workspace,
        "rebinding",
        format!("http://localhost:{}/public.git", allowed.port),
    );
    let resolver = TableResolver::new(&[("localhost", "127.0.0.2")]);

    let cache = tempfile::tempdir().expect("cache");
    let producer = hosted_with(
        &db,
        cache.path(),
        allow(&["127.0.0.2"]),
        Some(Arc::clone(&resolver) as Arc<dyn HostResolver>),
    );
    let reports = producer.sweep(std::slice::from_ref(&rebinding)).await;
    let (allowed_requests, internal_requests) = (allowed.take_requests(), internal.take_requests());
    log.record(format_args!(
        "{reports:#?}\nallowed: {allowed_requests:#?}\ninternal: {internal_requests:#?}"
    ));
    assert!(
        reports[0].outcome.as_ref().is_ok_and(|sweep| sweep.baselined),
        "{:?}",
        reports[0].outcome
    );
    assert_eq!(
        store.ref_tips(ORG, &workspace, "rebinding").await.unwrap().get("main"),
        Some(&allowed_tip),
        "the sweep fetched from the vetted address"
    );
    assert!(
        internal_requests.is_empty(),
        "the rebound address was reached: {internal_requests:?}"
    );
    assert!(!allowed_requests.is_empty());
    assert_eq!(resolver.lookups.load(Ordering::SeqCst), 1, "resolved once");
}

/// A redirect is not followed: an allow-listed remote that answers with a
/// redirect to a refused address (the same loopback address on another
/// port, which is not allow-listed) fails the sweep, and the refused server
/// sees no request. Git's default (`http.followRedirects=initial`) would
/// follow it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redirect_to_a_refused_host_is_not_followed() {
    let mut log = FailureLog::new("workspace-feed", "egress_redirect");
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, _) = served(dir.path(), "internal");
    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).expect("empty root");
    let refused = GitHttpServer::start(&root, ServerOptions::default()).expect("bind");
    let front = GitHttpServer::start(
        &empty,
        ServerOptions {
            redirect_to: Some(format!("http://{}", refused.authority())),
            ..ServerOptions::default()
        },
    )
    .expect("bind");
    let db = open_db(dir.path()).await;
    let store = WorkspaceFeedStore::new(db.pool());
    let workspace = workspace_uid();
    // The front is allow-listed by name only; the resolver gives the name
    // the front's address (see "Mocks").
    let redirected = tracked(
        &workspace,
        "redirected",
        format!("http://forge.feed.test:{}/public.git", front.port),
    );
    let resolver = TableResolver::new(&[("forge.feed.test", "127.0.0.1")]);

    let cache = tempfile::tempdir().expect("cache");
    let producer = hosted_with(
        &db,
        cache.path(),
        allow(&["forge.feed.test"]),
        Some(resolver as Arc<dyn HostResolver>),
    );
    let reports = producer.sweep(std::slice::from_ref(&redirected)).await;
    let (front_requests, refused_requests) = (front.take_requests(), refused.take_requests());
    log.record(format_args!(
        "{reports:#?}\nfront: {front_requests:#?}\nrefused: {refused_requests:#?}"
    ));
    let error = reports[0].outcome.as_ref().expect_err("the redirect is not followed");
    assert!(
        format!("{error:#}").contains("repository redirected is unreachable"),
        "{error:#}"
    );
    assert!(
        !front_requests.is_empty(),
        "the allow-listed front was asked"
    );
    assert!(
        refused_requests.is_empty(),
        "the redirect reached the refused server: {refused_requests:?}"
    );
    assert!(!store.is_baselined(ORG, &workspace, "redirected").await.unwrap());
}
