// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production hosted server on the real ephemeral PostgreSQL for the
//! Manager's multi-tenant tests (FM22): a multi-tenant server cannot start on
//! PostgreSQL without the forced-RLS foundation (`ensure_hosted_db_foundation`
//! runs the platform schema and refuses an unsafe database), so this builds
//! the shape `ByoCell` of `hosted_boot_pg.rs` builds, reduced to what the
//! Manager needs: the one-shot migration, the restricted request, worker,
//! maintenance and gateway logins, `platform.byo_executor_enabled`, and for
//! each tenant a user, an organization, a team and one live executor, served
//! by `DefaultServerDependencies` and `Server`, as production boots it.
//!
//! Included, after `manager_hub.rs`, by `#[path = "common/hosted_pg_hub.rs"]`.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_auth::{AccessTokenClaims, JwtConfig, create_access_token};
use ah_local_db::{
    DEFAULT_CELL_ID, Database, ExecutorGatewayStore, IssuedSvidRow, IssuedSvidStore, PoolConfig,
    ServerNodeStore,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use ah_rest_server::config::PlatformConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
use sqlx::AnyPool;
use sqlx::any::{AnyPoolOptions, install_default_drivers};

use crate::manager_hub::{Auth, Hub};

pub const JWT_SECRET: &str = "manager-hosted-pg-test-secret-long-enough-for-hmac-256-bits";
/// The deployment key the hosted server signs session capability tokens with:
/// a test mints the token of a session it found with it.
pub const SDK_TOKEN_KEY: [u8; 32] = [0x5d; 32];
const WORKER_PASSWORD: &str = "ah_worker_test_pw";
const GATEWAY_PASSWORD: &str = "ah_executor_gateway_test_pw";

fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

fn trusted_jwt() -> JwtConfig {
    JwtConfig {
        secret: JWT_SECRET.to_string(),
        access_token_ttl_secs: 900,
        refresh_token_ttl_secs: 604_800,
        issuer: Some("https://platform.agentharbor.test".to_string()),
        audience: Some("agent-harbor-rest".to_string()),
    }
}

fn bearer_for_org(user_id: &str, email: &str, org_id: &str) -> String {
    let config = trusted_jwt();
    let claims = AccessTokenClaims {
        sub: user_id.to_string(),
        email: email.to_string(),
        tenant_id: None,
        org_id: Some(org_id.to_string()),
        role: None,
        iss: config.issuer.clone(),
        aud: config.audience.clone(),
        exp: chrono::Utc::now().timestamp() + 900,
        iat: chrono::Utc::now().timestamp(),
    };
    format!("Bearer {}", create_access_token(&config, &claims).unwrap())
}

fn url_with_database(admin_url: &str, dbname: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("url has scheme");
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((head, q)) => (head, Some(q)),
        None => (rest, None),
    };
    let authority = authority_and_path
        .rsplit_once('/')
        .map(|(a, _)| a)
        .unwrap_or(authority_and_path);
    match query {
        Some(q) => format!("{scheme}://{authority}/{dbname}?{q}"),
        None => format!("{scheme}://{authority}/{dbname}"),
    }
}

fn url_with_login(url: &str, role: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has scheme");
    let host_and_db = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    format!("{scheme}://{role}:{password}@{host_and_db}")
}

async fn pool_for(url: &str) -> AnyPool {
    install_default_drivers();
    AnyPoolOptions::new()
        .max_connections(5)
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("connecting to {url} failed: {e}"))
}

async fn schema_pool(url: &str, names: &PgNames) -> AnyPool {
    install_default_drivers();
    let set_search_path = format!("SET search_path = {}", names.schema);
    AnyPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _meta| {
            let stmt = set_search_path.clone();
            Box::pin(async move {
                sqlx::query(&stmt).execute(conn).await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect with search_path failed: {e}"))
}

fn test_executor_ca() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let directory = tempfile::tempdir().expect("create executor CA fixture directory");
    let cert_path = directory.path().join("executor-ca.pem");
    let key_path = directory.path().join("executor-ca-key.pem");
    let mut params =
        CertificateParams::new(Vec::<String>::new()).expect("create executor CA parameters");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "Manager Test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().expect("generate executor CA key");
    let cert = params.self_signed(&key).expect("self-sign executor CA");
    std::fs::write(&cert_path, cert.pem()).expect("write executor CA certificate");
    std::fs::write(&key_path, key.serialize_pem()).expect("write executor CA key");
    (directory, cert_path, key_path)
}

fn feature(name: &str) -> ah_domain_types::executor_features::FeatureDescriptor {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    FeatureDescriptor {
        name: FeatureName::new(name).expect("canonical feature name"),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// One tenant of the hosted hub.
#[derive(Debug, Clone)]
pub struct HostedTenant {
    pub org_id: String,
    pub team_id: String,
    pub executor_id: String,
    /// The tenant's one user, an owner of its organization.
    pub user_id: String,
}

/// What stays alive while the hub serves, and releases the fixture's
/// cluster-global roles when dropped.
struct Fixture {
    _fixture: HostedFixture,
    _ca: tempfile::TempDir,
    _workdir: tempfile::TempDir,
    _workspace: Option<tempfile::TempDir>,
}

/// The deployment key the hosted server seals executor credential grants
/// with: a test redeems a command's grant with it, as the gateway does.
pub const EXECUTOR_CREDENTIAL_KEY: [u8; 32] = [0x6e; 32];

/// One running replica of the production hosted server.
struct Running {
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
    background: Vec<tokio::task::AbortHandle>,
}

impl Running {
    /// Stop it the way production does, and its background workers (the
    /// hosted job runners among them) with it.
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
        for background in self.background.drain(..) {
            background.abort();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
        for background in self.background.drain(..) {
            background.abort();
        }
    }
}

/// Boot and serve the production hosted server with `config`; its origin.
async fn serve(config: ServerConfig) -> (String, Running) {
    let dependencies = Box::pin(DefaultServerDependencies::new(config.clone()))
        .await
        .expect("hosted dependencies");
    let (state, background) = dependencies.into_state_with_abort_handles();
    let server = Box::pin(Server::with_state(config, state))
        .await
        .expect("the production hosted server starts");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        let _ = bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });
    (
        base,
        Running {
            shutdown: Some(shutdown),
            handle: Some(handle),
            background,
        },
    )
}

/// What a test reaches below the hub's HTTP surface: the database as its
/// owner, the executors' gateway login (to claim a command and redeem its
/// credentials as a connected executor does), and the server, to restart it.
pub struct HostedControl {
    /// The database's owner: reads every table, row security aside.
    pub admin: AnyPool,
    /// The executor gateway login.
    pub gateway: AnyPool,
    /// The gateway node the executors are connected through.
    pub gateway_id: String,
    /// The configuration the server runs with (a clone: its Manager slots
    /// and installers are shared handles with the running server's, until
    /// [`Self::restart_fresh`] replaces them).
    pub config: ServerConfig,
    running: Option<Running>,
}

impl HostedControl {
    /// Stop the server and boot it again on the same database with the same
    /// configuration, as a deployment restarts a replica; the new origin.
    /// The configuration is a clone of the first boot's, so the Manager
    /// installers that boot recorded in memory are this one's too (a real
    /// restart starts with none).
    pub async fn restart(&mut self) -> String {
        if let Some(running) = self.running.take() {
            Box::pin(running.stop()).await;
        }
        let (base, running) = Box::pin(serve(self.config.clone())).await;
        self.running = Some(running);
        base
    }

    /// [`Self::restart`] as a deployment really restarts a replica: a new
    /// process, whose configuration shares nothing in memory with the first
    /// boot's. Every shared in-memory handle of the configuration (the Manager
    /// slots and installers, the adopted baseline, the evaluation slot, the
    /// conversations, the inbox claims, the AREQ ledger, the fleet upstream and
    /// the badge delivery) is a fresh one, as `ServerConfig::default()` makes
    /// it; everything else is the first boot's. What survives is the database.
    /// The new origin.
    pub async fn restart_fresh(&mut self) -> String {
        if let Some(running) = self.running.take() {
            Box::pin(running.stop()).await;
        }
        let fresh = ServerConfig::default();
        self.config = ServerConfig {
            fleet_upstream: fresh.fleet_upstream,
            badge_observation_delivery: fresh.badge_observation_delivery,
            manager_evaluation: fresh.manager_evaluation,
            manager_tenants: fresh.manager_tenants,
            manager_adopted: fresh.manager_adopted,
            inbox_claims: fresh.inbox_claims,
            areq_ledger: fresh.areq_ledger,
            manager_conversations: fresh.manager_conversations,
            ..self.config.clone()
        };
        let (base, running) = Box::pin(serve(self.config.clone())).await;
        self.running = Some(running);
        base
    }

    /// The hard deadline of `session_id`'s placement, in Unix seconds, as the
    /// server computes it (`ah_local_db::hosted_session_deadline`: when it was
    /// placed plus the configured maximum session lifetime): the lifetime of
    /// the session.
    pub async fn session_deadline_unix(&self, session_id: &str) -> i64 {
        let assigned_at: String = sqlx::query_scalar(
            "SELECT assigned_at FROM public.hosted_executor_assignments WHERE session_id = $1",
        )
        .bind(session_id)
        .fetch_one(&self.admin)
        .await
        .unwrap_or_else(|error| panic!("the placement of {session_id}: {error}"));
        ah_local_db::hosted_session_deadline(
            &assigned_at,
            self.config.platform.max_session_lifetime_secs(),
        )
        .unwrap_or_else(|| panic!("the placement time {assigned_at} of {session_id} parses"))
        .timestamp()
    }

    /// The next durable command the server enqueued for `tenant`'s executor,
    /// claimed as its gateway connection claims it, waiting up to `within`:
    /// the command and the request it carries. `None` when none came.
    pub async fn claim(
        &self,
        tenant: &HostedTenant,
        within: std::time::Duration,
    ) -> Option<(
        ah_local_db::ClaimedCommand,
        ah_executor_control_proto::PullRpcRequest,
    )> {
        let commands = ah_local_db::CommandStore::new(&self.gateway);
        let connection = [ah_local_db::OwnedExecutor::in_org(
            tenant.executor_id.clone(),
            tenant.org_id.clone(),
        )];
        let until = tokio::time::Instant::now() + within;
        let claimed = loop {
            if let Some(command) = commands
                .claim_next_for(&self.gateway_id, &connection, 60)
                .await
                .expect("the gateway login claims a hosted command")
            {
                break command;
            }
            if tokio::time::Instant::now() >= until {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let envelope: serde_json::Value = serde_json::from_str(
            claimed.payload.as_deref().expect("the command carries its pull-RPC envelope"),
        )
        .expect("decode the durable command envelope");
        let request = serde_json::from_value(
            envelope.get("request").cloned().expect("the envelope has a request"),
        )
        .expect("decode the executor-delivered request");
        Some((claimed, request))
    }

    /// Redeem the credential reference of `request`, the request command
    /// `command_id` carries, as `tenant`'s executor redeems it over its own connection
    /// (`ah_cli::agent::access_point::redeem_executor_credentials`): the
    /// credentials the grant releases, none when the command carries no
    /// reference.
    pub async fn redeem(
        &self,
        tenant: &HostedTenant,
        command_id: &str,
        request: &ah_executor_control_proto::PullRpcRequest,
    ) -> Vec<ah_executor_control_proto::AgentCredentialEnv> {
        let ah_executor_control_proto::PullRpcRequest::ExecuteAgent {
            credential_env,
            credential_reference,
            ..
        } = request
        else {
            panic!("expected an agent launch: {request:?}");
        };
        assert!(
            credential_env.is_empty(),
            "a durable command must carry no credential value: {request:?}"
        );
        let Some(reference) = credential_reference else {
            return Vec::new();
        };
        let key = ah_local_db::ExecutorCredentialKey::from_bytes(&EXECUTOR_CREDENTIAL_KEY)
            .expect("the test's executor credential key");
        let plaintext = ah_local_db::ExecutorCredentialGrantStore::new(&self.gateway)
            .redeem(
                &key,
                &ah_local_db::GrantBinding {
                    org_id: &tenant.org_id,
                    executor_id: &tenant.executor_id,
                    command_id,
                },
                reference,
            )
            .await
            .expect("the command's own executor redeems its credential reference");
        serde_json::from_slice::<ah_executor_control_proto::CredentialBundle>(&plaintext)
            .expect("a redeemed bundle decodes")
            .credential_env
    }
}

/// Start the production hosted server on a fresh database of the ephemeral
/// cluster with `tenants` tenants, each with one live executor. With
/// `manager`, the server is configured with a Manager agent and where its
/// sessions are made from, as a daemon configures one.
pub async fn start(tenants: usize, manager: bool) -> (Hub, Vec<HostedTenant>) {
    let (mut hub, tenants, control) = Box::pin(start_with_control(tenants, manager)).await;
    hub.keep(Box::new(control));
    (hub, tenants)
}

/// [`start`], with the [`HostedControl`] of the hub.
pub async fn start_with_control(
    tenants: usize,
    manager: bool,
) -> (Hub, Vec<HostedTenant>, HostedControl) {
    install_default_drivers();
    let admin_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres:") || url.starts_with("postgresql:"))
        .expect("DATABASE_URL must name the real ephemeral PostgreSQL; refusing a vacuous pass");
    let dbname = format!("fm22_{}", uniq());
    let admin_root = pool_for(&admin_url).await;
    sqlx::raw_sql(format!("CREATE DATABASE {dbname}").as_str())
        .execute(&admin_root)
        .await
        .unwrap_or_else(|e| panic!("CREATE DATABASE {dbname} failed: {e}"));
    admin_root.close().await;
    let url = url_with_database(&admin_url, &dbname);
    let admin = pool_for(&url).await;
    let mut names = PgNames::with_suffix(&uniq());
    names.schema = "public".to_string();
    let log_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/rest");
    let fixture = HostedFixture::with_database(&log_dir, &admin_url, &dbname, &names);
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .unwrap_or_else(|error| panic!("prepare the product catalog and platform roles: {error:#?}"));
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;

    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    sqlx::raw_sql(&format!(
        "ALTER ROLE {delivery_worker} LOGIN PASSWORD '{WORKER_PASSWORD}'; \
         ALTER ROLE {delivery_worker} SET search_path = {schema}, public;",
        schema = names.schema,
    ))
    .execute(&admin)
    .await
    .expect("make the worker role a direct restricted login");
    let worker_url = url_with_login(&url, &delivery_worker, WORKER_PASSWORD);

    let gateway_role = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive product executor gateway role");
    sqlx::raw_sql(&format!(
        "ALTER ROLE {gateway_role} PASSWORD '{GATEWAY_PASSWORD}'; \
         ALTER ROLE {gateway_role} SET search_path = {schema}, public;",
        schema = names.schema,
    ))
    .execute(&admin)
    .await
    .expect("give the executor gateway login a credential");
    let gateway_url = url_with_login(&url, &gateway_role, GATEWAY_PASSWORD);
    let gateway_db = Database::connect_existing_postgres(&gateway_url, &PoolConfig::default())
        .await
        .expect("connect as the executor gateway login");
    let gateway = gateway_db.pool().clone();
    let gateway_id = format!("fm22-gateway-{}", uniq());
    ServerNodeStore::new(&gateway)
        .register(
            &gateway_id,
            "fm22-gateway",
            &format!("internal-{gateway_id}"),
        )
        .await
        .expect("the gateway login registers its node");

    let seed = schema_pool(&url, &names).await;
    let mut hosted = Vec::new();
    let mut auth = HashMap::new();
    for index in 0..tenants {
        let tenant_tag = format!("t{index}");
        let email = format!("fm22-{tenant_tag}-{}@example.test", uniq());
        let user_id = uuid::Uuid::new_v4().to_string();
        let verified_type: String = sqlx::query_scalar(
            "SELECT data_type FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = 'users' \
               AND column_name = 'email_verified'",
        )
        .fetch_one(&seed)
        .await
        .expect("inspect prepared users storage");
        let insert = if verified_type == "boolean" {
            "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, true)"
        } else {
            "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, 1)"
        };
        sqlx::query(insert)
            .bind(&user_id)
            .bind(&email)
            .bind("Manager Test User")
            .execute(&seed)
            .await
            .unwrap();
        let org_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status, plan) \
             VALUES ($1::uuid, $2, $3, 'active', 'team')",
        )
        .bind(&org_id)
        .bind("Manager Test Org")
        .bind(format!("fm22-{tenant_tag}-{}", uniq()))
        .execute(&seed)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'owner')",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&org_id)
        .bind(&user_id)
        .execute(&seed)
        .await
        .unwrap();
        let team_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) \
             VALUES ($1, $2::uuid, $3, $4, 'active')",
        )
        .bind(&team_id)
        .bind(&org_id)
        .bind(format!("FM22 {tenant_tag}"))
        .bind(format!("fm22-{tenant_tag}-team-{}", uniq()))
        .execute(&seed)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
             VALUES ($1, $2, $3::uuid, $4, 'member', 'active')",
        )
        .bind(format!("membership-{}", uniq()))
        .bind(&team_id)
        .bind(&org_id)
        .bind(&user_id)
        .execute(&seed)
        .await
        .unwrap();
        let executor_id = format!("fm22-{tenant_tag}-executor-{}", uniq());
        let serial = format!("c0ffee{}", uniq());
        let now = chrono::Utc::now().timestamp();
        IssuedSvidStore::new(&seed)
            .record_issued(&IssuedSvidRow {
                serial_hex: serial.clone(),
                tenant: org_id.clone(),
                team_id: Some(team_id.clone()),
                owner_user_id: None,
                project: None,
                vm_id: executor_id.clone(),
                spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor_id}"),
                issued_at: now - 1,
                expires_at: now + 3_600,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("record the executor's issued SVID");
        let claim = ExecutorGatewayStore::new(&gateway)
            .claim_authorized(
                DEFAULT_CELL_ID,
                &executor_id,
                &org_id,
                &gateway_id,
                3_600,
                &serial,
            )
            .await
            .expect("the gateway login claims the executor connection");
        assert!(claim.claimed, "a fresh BYO gateway claim must win");
        ah_local_db::ExecutorFeaturesStore::new(&gateway)
            .replace_features_for_org(
                &executor_id,
                &org_id,
                &[
                    feature("os.linux"),
                    feature(ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE),
                ],
            )
            .await
            .expect("the gateway login writes the executor's inventory");
        auth.insert(
            org_id.clone(),
            (bearer_for_org(&user_id, &email, &org_id), team_id.clone()),
        );
        hosted.push(HostedTenant {
            org_id,
            team_id,
            executor_id,
            user_id,
        });
    }
    seed.close().await;

    let (ca, ca_cert, ca_key) = test_executor_ca();
    let workdir = tempfile::tempdir().expect("a directory outside any repository");
    let workspace = manager
        .then(|| crate::manager_hub::journal_workspace("* The release train left on time\n"));
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some((vec![0x42u8; 32], "manager-test-kek-v1".to_string())),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(ca_cert),
            executor_svid_ca_key_path: Some(ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&SDK_TOKEN_KEY),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(
                &EXECUTOR_CREDENTIAL_KEY,
            ),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };
    if let Some(workspace) = &workspace {
        config.manager_agent = Some(Ok(crate::manager_hub::manager_choice()));
        config.manager_spawn = Some(ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig {
            seed: crate::manager_hub::context_of(workspace),
            workdir: workdir.path().join("manager"),
            feed_state: workdir.path().join("manager-feed"),
        });
    }
    let (base, running) = Box::pin(serve(config.clone())).await;
    let feed_state = workspace.is_some().then(|| workdir.path().join("manager-feed"));
    let keep = Fixture {
        _fixture: fixture,
        _ca: ca,
        _workdir: workdir,
        _workspace: workspace,
    };
    let mut hub = Hub::served_at(base, Auth::Hosted(auth), vec![Box::new(keep)]);
    hub.feed_state = feed_state;
    let control = HostedControl {
        admin,
        gateway,
        gateway_id,
        config,
        running: Some(running),
    };
    (hub, hosted, control)
}
