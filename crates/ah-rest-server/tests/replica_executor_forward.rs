// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FHA-M9 (G2): an executor's pull RPCs reach it through the hub replica that
//! holds its connection (`specs/Durable-Execution-State-and-HA.md` § 4, "Route
//! rows name a session's executor").
//!
//! Two replicas run in this process: B serves its internal endpoint on a real
//! mutual-TLS listener (certificates of a CA the test generates), and A routes
//! through a real [`ReplicaExecutorRouter`]. Both read and write one real
//! database: the route rows, the executors' gateway rows and the replicas'
//! `server_nodes` rows.
//!
//! **Why this is not in `ah-cli/tests/hub_ha_replicas.rs`:** those replicas are
//! separate `ah` processes, and a session gets an executor route only when a
//! real executor connects over the enrollment QUIC channel, which the
//! two-process harness cannot stand up. Here B's real `StaticExecutorRouter`
//! is given the route directly.
//!
//! **The one stub, and why:** the executor itself. [`RecordingExecutor`] is
//! the `ExecutorPullClient` B's route holds, in place of a QUIC connection to
//! a real executor: the code under test is everything between A's router and
//! that client, and the stub records the exact request that reached it so the
//! test can assert it arrived intact.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_executor_control_proto::{BranchSummary, BranchesPayload, PullRpcRequest, PullRpcResponse};
use ah_local_db::{
    DEFAULT_CELL_ID, Database, ExecutorGatewayStore, ExecutorSessionRoute,
    ExecutorSessionRouteStore, ServerNodeStore, TenantContext,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::executor_routing::{
    ExecutorPullClient, ExecutorRoute, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
};
use ah_rest_server::replica_forward::{
    FORWARD_PULL_PATH, ForwardedPull, InternalTls, PullOutcome, ReplicaExecutorRouter,
    ReplicaPeers, internal_router,
};
use ah_rest_server::tls_serve::{FixedServerTls, serve_tls};

/// The executor B's route holds (see the header): it records each request and
/// answers one fixed response.
struct RecordingExecutor {
    seen: Mutex<Vec<PullRpcRequest>>,
    response: PullRpcResponse,
}

impl RecordingExecutor {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            response: PullRpcResponse::Branches(BranchesPayload {
                branches: vec![BranchSummary {
                    id: "branch-on-b".to_string(),
                    head_snapshot_id: "snap-1".to_string(),
                    workspace_path: Some("/work/on-b".to_string()),
                    session_id: None,
                    name: Some("answered by the executor on b".to_string()),
                }],
            }),
        })
    }

    fn seen(&self) -> Vec<PullRpcRequest> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl ExecutorPullClient for RecordingExecutor {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        self.seen.lock().unwrap().push(request);
        Ok(self.response.clone())
    }
}

/// The deployment's internal CA and a leaf for one replica (server and
/// client auth, valid for loopback), as PEM: (chain, key, ca).
fn issue(ca: &(rcgen::Certificate, rcgen::KeyPair), node: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    params.distinguished_name.push(rcgen::DnType::CommonName, node);
    params.subject_alt_names.push(rcgen::SanType::IpAddress(std::net::IpAddr::from([
        127, 0, 0, 1,
    ])));
    params.extended_key_usages = vec![
        rcgen::ExtendedKeyUsagePurpose::ServerAuth,
        rcgen::ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.signed_by(&key, &ca.0, &ca.1).unwrap();
    (
        cert.pem().into_bytes(),
        key.serialize_pem().into_bytes(),
        ca.0.pem().into_bytes(),
    )
}

fn internal_ca() -> (rcgen::Certificate, rcgen::KeyPair) {
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name.push(rcgen::DnType::CommonName, "test internal CA");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    (cert, key)
}

/// Replica B serving its internal endpoint, replica A's router, and the one
/// database both use.
struct Replicas {
    _dir: tempfile::TempDir,
    db: Database,
    b_local: Arc<StaticExecutorRouter>,
    b_url: String,
    a_router: ReplicaExecutorRouter,
    a_client: reqwest::Client,
}

async fn replicas() -> Replicas {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_memory().await.expect("the database");
    let pool = db.pool().clone();

    // B's server state, for its internal router.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.path().join("b.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("b's state");
    let (state_b, _abort) = deps.into_state_with_abort_handles();

    let ca = internal_ca();
    let (chain, key, ca_pem) = issue(&ca, "b");
    let tls_b = InternalTls::from_pem(&chain, &key, &ca_pem).expect("b's TLS");
    let (chain, key, ca_pem) = issue(&ca, "a");
    let tls_a = InternalTls::from_pem(&chain, &key, &ca_pem).expect("a's TLS");

    let b_local = Arc::new(StaticExecutorRouter::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_url = format!(
        "https://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );
    tokio::spawn(serve_tls(
        listener,
        internal_router(state_b, Some(b_local.clone())),
        Arc::new(FixedServerTls(tls_b.server)),
        true,
        std::future::pending::<()>(),
    ));

    let nodes = ServerNodeStore::new(&pool);
    nodes.register("b", "v", &b_url).await.unwrap();
    nodes.register("a", "v", "https://127.0.0.1:9").await.unwrap();

    let peers_b = ReplicaPeers::new("b".to_string(), pool.clone(), tls_b.client, 30);
    assert!(peers_b.record_routes(&b_local), "b records its routes");
    let peers_a = ReplicaPeers::new("a".to_string(), pool, tls_a.client.clone(), 30);
    let a_router = ReplicaExecutorRouter::new(Arc::new(StaticExecutorRouter::new()), peers_a);
    Replicas {
        _dir: dir,
        db,
        b_local,
        b_url,
        a_router,
        a_client: tls_a.client,
    }
}

fn org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

/// Wait until B's route of `session_id` is recorded as a row.
async fn routed_row(db: &Database, session_id: &str) -> ExecutorSessionRoute {
    let store = ExecutorSessionRouteStore::new(db.pool());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(route) = store.get(session_id).await.unwrap() {
            return route;
        }
        assert!(
            Instant::now() < deadline,
            "b never recorded the route of {session_id}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn list_branches() -> PullRpcRequest {
    PullRpcRequest::ListBranches {
        workspace_path: Some("/work/on-b".to_string()),
    }
}

/// FHA-M9 (G2): with an executor connected to replica B, a pull RPC for its
/// session on replica A reaches it: A's router finds the route row and the
/// executor's live gateway row naming B, forwards the request to B over
/// mutual TLS, B calls the executor, and A gets the executor's response. The
/// executor received exactly the request A was given. Fails when A cannot
/// route a session B holds.
#[tokio::test]
async fn a_pull_rpc_on_a_reaches_an_executor_connected_to_b() {
    let replicas = replicas().await;
    let executor = RecordingExecutor::new();
    replicas
        .b_local
        .set_executor_route_with_tenant("sess-on-b", "exec-b", org(), executor.clone())
        .await;
    ExecutorGatewayStore::new(replicas.db.pool())
        .claim(DEFAULT_CELL_ID, "exec-b", &org(), "b", 30)
        .await
        .unwrap();
    let row = routed_row(&replicas.db, "sess-on-b").await;
    assert_eq!(row.executor_id, "exec-b");
    assert_eq!(row.org_id.as_deref(), Some(org().as_str()));

    let route = replicas
        .a_router
        .route_session_for_tenant(&TenantContext::default(), "sess-on-b")
        .await;
    let Some(ExecutorRoute::Executor {
        executor_id,
        client,
        ..
    }) = route
    else {
        panic!("a routes the session to its executor on b");
    };
    assert_eq!(executor_id, "exec-b");
    let response = client.call(list_branches()).await.expect("the executor's response");
    assert_eq!(response, executor.response);
    assert_eq!(
        executor.seen(),
        vec![list_branches()],
        "the request arrived intact"
    );
}

/// FHA-M9 (G2): a route row whose executor has no live gateway row (its
/// replica died, or the lease expired) is answered unreachable at once: a
/// transport error naming origin_unreachable, which the handlers answer 503,
/// with no wait and nothing sent to the dead replica.
#[tokio::test]
async fn a_route_whose_executor_has_no_live_gateway_is_unreachable_at_once() {
    let replicas = replicas().await;
    let routes = ExecutorSessionRouteStore::new(replicas.db.pool());
    let gateways = ExecutorGatewayStore::new(replicas.db.pool());
    // One executor never had a gateway row; the other's expired with b.
    gateways.claim(DEFAULT_CELL_ID, "exec-expired", &org(), "b", -60).await.unwrap();
    for (session, executor) in [("sess-gone", "exec-gone"), ("sess-expired", "exec-expired")] {
        routes
            .upsert(&ExecutorSessionRoute {
                session_id: session.to_string(),
                org_id: Some(org()),
                executor_id: executor.to_string(),
                executor_session_id: session.to_string(),
            })
            .await
            .unwrap();
        let started = Instant::now();
        let Some(ExecutorRoute::Executor { client, .. }) = replicas
            .a_router
            .route_session_for_tenant(&TenantContext::default(), session)
            .await
        else {
            panic!("a route row still routes {session} to its executor");
        };
        match client.call(list_branches()).await {
            Err(PullClientError::Transport(message)) => {
                assert!(message.contains("origin_unreachable"), "{message}")
            }
            other => panic!("{session}: expected origin_unreachable, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{session} answered at once, not after a wait: {:?}",
            started.elapsed()
        );
    }
}

/// FHA-M9 (G2): the replica holding the executor serves a forwarded pull RPC
/// only for the route's own organization, exactly: a route of one
/// organization is refused to a forward of another and to a forward without
/// one, and a route registered without an organization is refused to a
/// forward that has one. The matching forwards are the positive controls.
#[tokio::test]
async fn a_forwarded_pull_for_another_organization_is_refused() {
    let replicas = replicas().await;
    let executor = RecordingExecutor::new();
    replicas
        .b_local
        .set_executor_route_with_tenant("sess-org", "exec-b", org(), executor.clone())
        .await;
    replicas
        .b_local
        .set_executor_route("sess-no-org", "exec-b", executor.clone())
        .await;
    let forward = |session: &str, org_id: Option<String>| {
        let client = replicas.a_client.clone();
        let url = format!("{}{FORWARD_PULL_PATH}", replicas.b_url);
        let body = ForwardedPull {
            session_id: session.to_string(),
            org_id,
            request: list_branches(),
        };
        async move {
            client
                .post(url)
                .json(&body)
                .send()
                .await
                .expect("b's internal listener")
                .json::<PullOutcome>()
                .await
                .expect("b's outcome")
        }
    };
    for (session, org_id) in [
        ("sess-org", Some("another-org".to_string())),
        ("sess-org", None),
        ("sess-no-org", Some(org())),
    ] {
        let outcome = forward(session, org_id.clone()).await;
        assert!(
            matches!(outcome, PullOutcome::Refused),
            "{session} forwarded as {org_id:?}: {outcome:?}"
        );
    }
    assert!(
        executor.seen().is_empty(),
        "no refused forward reached the executor"
    );

    for (session, org_id) in [("sess-org", Some(org())), ("sess-no-org", None)] {
        let outcome = forward(session, org_id.clone()).await;
        assert!(
            matches!(outcome, PullOutcome::Response { .. }),
            "{session} forwarded as {org_id:?} is served: {outcome:?}"
        );
    }
    assert_eq!(executor.seen().len(), 2);
}
