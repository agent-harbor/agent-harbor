// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA1 end-to-end: the workspace catalog and enrollment against a **real
//! hosted server**.
//!
//! `specs/Workspace-Repositories.md` §"Identity" and `specs/Workspaces.md`
//! §"Multi-tenant scoping". Each test boots the production `ah-rest-server`
//! through `Server::new` in its real-hosted shape — multi-tenant, platform
//! enabled, PostgreSQL migrated and converged by the one-shot `ah-migrate`
//! (forced row-level security), served by the restricted request login — binds
//! it on loopback, and drives it with the real REST client and the real `ah`
//! binary. Teams, team roles and organization memberships are real rows; the
//! server resolves every request's team and role live from them.
//!
//! It also carries NSP1's agreement of `ah starting-points` and the REST
//! endpoints of named starting-point definitions, scoped by team
//! (`e2e_nsp1_cli_and_rest_agree`).
//!
//! The same hosted server also carries WA4's team and tenant scoping of
//! execution profile publication and published revisions
//! (`e2e_wa4_hosted_publication_and_revisions_are_team_scoped`), which needs
//! exactly these real teams, roles and organizations.
//!
//! The `ah` binary runs with `HOME`, the XDG directories and `AH_HOME` pointed
//! into the test (one directory per simulated machine) and every inherited
//! `AH_*` variable removed, so no developer configuration or state is read or
//! written.
//!
//! # Mocks
//!
//! None. The bearer tokens are minted by the test with the server's configured
//! signing secret, issuer and audience, exactly as the platform's login issues
//! them: the sign-in flow is not what these tests are about, and the server
//! treats a token only as a claim of identity — it re-reads the user's
//! organization role and team membership from the database on every request.
//!
//! PostgreSQL is mandatory (`DATABASE_URL`, provided by the `just test-*`
//! recipes' ephemeral cluster); its absence fails the test rather than
//! skipping it. The binary is in nextest's `shared-pgcrypto-authority` group:
//! each fixture briefly joins the cluster-global `ah_crypto_executor` role.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use ah_rest_api_contract::{CreateWorkspaceRequest, Workspace, WorkspaceEnrollmentState};
use ah_rest_client::{AuthConfig, AuthMethod, RestClient, RestClientError};
use ah_rest_server::{DeploymentMode, Server, ServerConfig, config::PlatformConfig};
use config_core::workspace_file::WORKSPACE_FILE_PATH;
use sqlx::AnyPool;
use sqlx::any::{AnyPoolOptions, install_default_drivers};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const JWT_SECRET: &str = "wa1-workspace-catalog-e2e-secret-long-enough-for-hmac-256";
const JWT_ISSUER: &str = "https://platform.wa1.test";
const JWT_AUDIENCE: &str = "agent-harbor-rest";
const WORKER_PASSWORD: &str = "wa1_catalog_worker_test_pw";
/// Keys a workspace file may set only from a configured tier.
const RELAXING_KEYS: &str = "[sandbox]\nallow-network = true\nrw-paths = [\"build\"]\n";

fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

fn admin_url() -> String {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres:") || url.starts_with("postgresql:"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    url
}

async fn pool(url: &str) -> AnyPool {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(install_default_drivers);
    AnyPoolOptions::new()
        .max_connections(4)
        .connect(url)
        .await
        .unwrap_or_else(|error| panic!("connect {url}: {error}"))
}

fn url_with_database(admin_url: &str, dbname: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("url has scheme");
    let (head, query) = match rest.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (rest, None),
    };
    let authority = head.rsplit_once('/').map(|(a, _)| a).unwrap_or(head);
    match query {
        Some(query) => format!("{scheme}://{authority}/{dbname}?{query}"),
        None => format!("{scheme}://{authority}/{dbname}"),
    }
}

fn url_with_login(url: &str, role: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has scheme");
    let host_and_db = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    format!("{scheme}://{role}:{password}@{host_and_db}")
}

/// A user of the hosted server, as the bearer token the platform would issue
/// for them.
#[derive(Clone)]
struct Principal {
    token: String,
}

/// The real hosted server, its database and the fixture that owns both.
struct HostedServer {
    base_url: String,
    seed: AnyPool,
    /// The server's workspace catalog events, subscribed to before it serves.
    events: std::sync::Arc<ah_rest_server::workspace_events::WorkspaceEvents>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    serving: Option<tokio::task::JoinHandle<Result<(), ah_rest_server::ServerError>>>,
    fixture: HostedFixture,
}

impl HostedServer {
    async fn start(log_dir: &Path) -> Self {
        // Boxed: the server's start-up future is large, and awaiting it
        // inline here would add a second copy of it to the test thread's
        // stack (a debug build overflowed it).
        Box::pin(Self::start_with(log_dir, None)).await
    }

    /// [`Self::start`] with the server's project materializer directory
    /// (`ServerConfig::execution.project_materializer_dir`) set, where it
    /// plans from recorded resolution snapshots.
    async fn start_with(log_dir: &Path, materializer_dir: Option<PathBuf>) -> Self {
        let admin_url = admin_url();
        let dbname = format!("wa1catalog_{}", uniq());
        let admin = pool(&admin_url).await;
        sqlx::raw_sql(&format!("CREATE DATABASE {dbname}"))
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("create database {dbname}: {error}"));
        admin.close().await;
        let url = url_with_database(&admin_url, &dbname);
        // Product and platform share `public`, as in production; the
        // cluster-global roles stay unique per fixture.
        let mut names = PgNames::with_suffix(&uniq());
        names.schema = "public".to_string();
        // From here on the guard releases the database and the roles even if
        // the test aborts (see `HostedFixture`).
        let fixture = HostedFixture::with_database(log_dir, &admin_url, &dbname, &names);

        run_migration(MigrationConfig {
            migration_database_url: url.clone(),
            org_context_key: test_support::org_context_key_for_tests(),
            hosted_migrator: test_support::hosted_migrator_for_tests(),
            phase: MigrationPhase::FullCurrent,
            platform_names: Some(names.clone()),
        })
        .await
        .expect("one-shot product + platform migration");
        let seed = pool(&url).await;
        let serving_url = test_support::prepare_request_login(&seed, &url, &names).await;
        let maintenance_url = test_support::prepare_maintenance_login(&seed, &url, &names).await;
        let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("derive the delivery worker role");
        sqlx::raw_sql(&format!(
            "ALTER ROLE {delivery_worker} LOGIN PASSWORD '{WORKER_PASSWORD}'; \
             ALTER ROLE {delivery_worker} SET search_path = public;"
        ))
        .execute(&seed)
        .await
        .expect("make the delivery worker a restricted login");
        let worker_url = url_with_login(&url, &delivery_worker, WORKER_PASSWORD);

        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("loopback"),
            database_path: serving_url.clone(),
            deployment_mode: DeploymentMode::MultiTenant,
            jwt_secret: Some(JWT_SECRET.to_string()),
            jwt_issuers: Some(vec![JWT_ISSUER.to_string()]),
            jwt_audiences: Some(vec![JWT_AUDIENCE.to_string()]),
            platform: PlatformConfig {
                enabled: true,
                local_identity_fixtures_enabled: false,
                serving_database_url: Some(serving_url),
                worker_database_url: Some(worker_url),
                maintenance_database_url: Some(maintenance_url),
                org_context_signer: Some(test_support::org_context_signer_for_tests()),
                sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
                executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(
                    &[0x6eu8; 32],
                ),
                sso_secrets_kek: Some((vec![0x42u8; 32], "wa1-catalog-test-kek-v1".to_string())),
                ..Default::default()
            },
            hosted_pg_names: Some(names.clone()),
            ..Default::default()
        };
        config.execution.project_materializer_dir = materializer_dir;
        let server = Server::new(config).await.expect("the real hosted server boots");
        let events = server.workspace_events();
        let bound = server.bind().await.expect("bind the hosted server");
        let base_url = format!("http://{}", bound.local_addr());
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let serving = tokio::spawn(async move {
            bound
                .serve_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        Self {
            base_url,
            seed,
            events,
            shutdown: Some(shutdown),
            serving: Some(serving),
            fixture,
        }
    }

    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(serving) = self.serving.take() {
            let _ = tokio::time::timeout(Duration::from_secs(30), serving).await;
        }
        self.seed.close().await;
        self.fixture.release().await;
    }

    async fn create_user(&self, label: &str) -> String {
        let user_id = uuid::Uuid::new_v4().to_string();
        // `users.email_verified` is an integer in the product catalog and a
        // boolean in the platform's; insert whichever this catalog has.
        let verified_type: String = sqlx::query_scalar(
            "SELECT data_type FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = 'users' \
               AND column_name = 'email_verified'",
        )
        .fetch_one(&self.seed)
        .await
        .expect("inspect users.email_verified");
        let insert = if verified_type == "boolean" {
            "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, true)"
        } else {
            "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, 1)"
        };
        sqlx::query(insert)
            .bind(&user_id)
            .bind(format!("{label}-{}@wa1.test", uniq()))
            .bind(label)
            .execute(&self.seed)
            .await
            .unwrap_or_else(|error| panic!("create user {label}: {error}"));
        user_id
    }

    async fn create_org(&self, label: &str) -> String {
        let org_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status, plan) \
             VALUES ($1::uuid, $2, $3, 'active', 'team')",
        )
        .bind(&org_id)
        .bind(label)
        .bind(format!("{label}-{}", uniq()))
        .execute(&self.seed)
        .await
        .unwrap_or_else(|error| panic!("create org {label}: {error}"));
        org_id
    }

    async fn create_team(&self, org_id: &str, label: &str) -> String {
        let team_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) \
             VALUES ($1, $2::uuid, $3, $4, 'active')",
        )
        .bind(&team_id)
        .bind(org_id)
        .bind(label)
        .bind(format!("{label}-{}", uniq()))
        .execute(&self.seed)
        .await
        .unwrap_or_else(|error| panic!("create team {label}: {error}"));
        team_id
    }

    /// A user who is a member of the organization, with a role of its own that
    /// is no operator's (a `viewer` only reads), and holds
    /// `team_role` in `team`, with a token naming that team.
    async fn member(&self, label: &str, org_id: &str, team_id: &str, team_role: &str) -> Principal {
        self.member_with_org_role(label, org_id, team_id, team_role, "member").await
    }

    /// A user who holds `org_role` in the organization and `team_role` in
    /// `team`, with a token naming that team.
    async fn member_with_org_role(
        &self,
        label: &str,
        org_id: &str,
        team_id: &str,
        team_role: &str,
        org_role: &str,
    ) -> Principal {
        let user_id = self.create_user(label).await;
        sqlx::query(
            "INSERT INTO org_members (id, org_id, user_id, role) \
             VALUES ($1, $2::uuid, $3, $4)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(org_id)
        .bind(&user_id)
        .bind(org_role)
        .execute(&self.seed)
        .await
        .unwrap_or_else(|error| panic!("org membership of {label}: {error}"));
        sqlx::query(
            "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
             VALUES ($1, $2, $3::uuid, $4, $5, 'active')",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(team_id)
        .bind(org_id)
        .bind(&user_id)
        .bind(team_role)
        .execute(&self.seed)
        .await
        .unwrap_or_else(|error| panic!("team membership of {label}: {error}"));
        Principal {
            token: mint_token(&user_id, org_id, team_id),
        }
    }

    fn client(&self, principal: &Principal) -> RestClient {
        RestClient::from_url(
            &self.base_url,
            AuthConfig {
                method: AuthMethod::bearer(principal.token.clone()),
                org_id: None,
                team_id: None,
                user_id: None,
            },
        )
        .expect("REST client")
    }

    /// Every catalog row with identity `uid`, as `team_id:enrollment_state:revision`,
    /// read as the database owner (no row security).
    async fn catalog_rows(&self, uid: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT COALESCE(team_id, 'org') || ':' || enrollment_state || ':' \
                    || COALESCE(source_revision, '-') \
             FROM workspaces WHERE uid = $1 ORDER BY team_id",
        )
        .bind(uid)
        .fetch_all(&self.seed)
        .await
        .expect("read catalog rows")
    }
}

/// A bearer token as the platform issues it (HS256, `sub`, `org_id`,
/// `active_team_id`, issuer, audience, expiry).
fn mint_token(user_id: &str, org_id: &str, team_id: &str) -> String {
    let claims = serde_json::json!({
        "sub": user_id,
        "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
        "iss": JWT_ISSUER,
        "aud": JWT_AUDIENCE,
        "org_id": org_id,
        "roles": [],
        "active_team_id": team_id,
    });
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode token")
}

/// One developer machine: its own `HOME`, XDG directories and `AH_HOME` (and so
/// its own local enrollment records).
struct Machine {
    home: PathBuf,
}

impl Machine {
    fn new(base: &Path, name: &str) -> Self {
        let home = base.join(format!("machine-{name}"));
        for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
            std::fs::create_dir_all(home.join(dir)).expect("machine home");
        }
        std::fs::write(home.join(".gitconfig"), "").expect("empty git config");
        Self { home }
    }

    /// Run `ah <args>` in `cwd` as `principal` (when given), logging the output.
    fn ah(
        &self,
        cwd: &Path,
        principal: Option<&Principal>,
        args: &[&str],
        log: &mut FailureLog,
    ) -> Output {
        self.ah_with_env(cwd, principal, args, &[], log)
    }

    /// [`Self::ah`] with extra environment variables (the invoking user's
    /// `AH_REMOTE_SERVER`, say).
    fn ah_with_env(
        &self,
        cwd: &Path,
        principal: Option<&Principal>,
        args: &[&str],
        env: &[(&str, &str)],
        log: &mut FailureLog,
    ) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("AH_") {
                cmd.env_remove(key);
            }
        }
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", self.home.join("ah"))
            .env("AH_LOG_LEVEL", "error")
            .env("GIT_CONFIG_GLOBAL", self.home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        if let Some(principal) = principal {
            cmd.env("AH_JWT", &principal.token);
        }
        for (key, value) in env {
            cmd.env(key, value);
        }
        let output = cmd.reliable_output().expect("run ah");
        log.output(
            &format!(
                "ah {} (in {}, home {}, env {env:?})",
                args.join(" "),
                cwd.display(),
                self.home.display()
            ),
            &output,
        );
        output
    }

    fn ah_ok(
        &self,
        cwd: &Path,
        principal: Option<&Principal>,
        args: &[&str],
        log: &mut FailureLog,
    ) -> String {
        let output = self.ah(cwd, principal, args, log);
        assert!(
            output.status.success(),
            "ah {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

fn log_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/wa1-catalog")
}

/// The trust tier `ah workspace show` reports for the loaded workspace file.
fn reported_trust(show: &str) -> String {
    let line = show
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("Workspace file:"))
        .unwrap_or_else(|| panic!("no `Workspace file:` line in:\n{show}"));
    line.split("(trust: ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("no trust tier in {line:?}"))
        .to_string()
}

/// The `id` the `.ah-workspace` at `root` carries, and whether it is
/// provisional.
fn declared_identity(root: &Path) -> Option<(String, bool)> {
    let text = std::fs::read_to_string(root.join(".ah-workspace")).ok()?;
    let table: toml::Table = text.parse().expect(".ah-workspace parses");
    let id = table.get("id")?.as_str()?.to_string();
    let provisional = table.get("provisional").and_then(toml::Value::as_bool).unwrap_or(false);
    Some((id, provisional))
}

/// The HTTP status a refused REST call carries.
fn refusal_status(error: &RestClientError) -> u16 {
    match error {
        RestClientError::ServerError { status, .. } => status.as_u16(),
        other => panic!("expected a server refusal, got {other}"),
    }
}

fn ids(workspaces: &[Workspace]) -> Vec<String> {
    workspaces.iter().map(|workspace| workspace.id.clone()).collect()
}

/// Real server. Workspaces are created, read and listed through the catalog
/// API; listing is scoped to the caller's team; two teams may use the same
/// name, a duplicate name within one team is refused.
///
/// Negative control: a member of another team cannot read the workspace (404),
/// while a second member of the owning team can.
///
/// Vacuity guard: both same-named workspaces are asserted to exist in the
/// database, so the per-team listing hides a real row rather than a missing one.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_catalog_api_create_read_list() {
    let mut log = FailureLog::new("wa1-catalog", "e2e_wa1_catalog_api_create_read_list");
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("catalog-org").await;
    let team_a = server.create_team(&org, "team-a").await;
    let team_b = server.create_team(&org, "team-b").await;
    let alice = server.member("alice", &org, &team_a, "member").await;
    let anna = server.member("anna", &org, &team_a, "viewer").await;
    let bob = server.member("bob", &org, &team_b, "member").await;

    let a = server
        .client(&alice)
        .create_workspace(&CreateWorkspaceRequest {
            name: "shared".to_string(),
        })
        .await
        .expect("team A creates `shared`");
    let b = server
        .client(&bob)
        .create_workspace(&CreateWorkspaceRequest {
            name: "shared".to_string(),
        })
        .await
        .expect("team B may use the same name");
    let duplicate = server
        .client(&alice)
        .create_workspace(&CreateWorkspaceRequest {
            name: "shared".to_string(),
        })
        .await
        .expect_err("a second `shared` in team A must be refused");
    let other = server
        .client(&alice)
        .create_workspace(&CreateWorkspaceRequest {
            name: "other".to_string(),
        })
        .await
        .expect("team A creates `other`");

    // Vacuity guard: two real rows share the name, one per team.
    let same_name: Vec<String> = sqlx::query_scalar(
        "SELECT team_id FROM workspaces WHERE name = 'shared' AND CAST(org_id AS TEXT) = $1 \
         ORDER BY team_id",
    )
    .bind(&org)
    .fetch_all(&server.seed)
    .await
    .expect("read same-named rows");

    let listed_a = server.client(&alice).list_workspaces().await.expect("alice lists");
    let listed_a_viewer = server.client(&anna).list_workspaces().await.expect("anna lists");
    let listed_b = server.client(&bob).list_workspaces().await.expect("bob lists");
    let read_a = server.client(&alice).get_workspace(&a.id).await.expect("alice reads");
    let read_a_viewer = server.client(&anna).get_workspace(&a.id).await.expect("anna reads");
    let read_by_b = server
        .client(&bob)
        .get_workspace(&a.id)
        .await
        .expect_err("team B must not read team A's workspace");
    // The real CLI against the same server lists the caller's team too.
    let machine = Machine::new(
        &std::env::temp_dir().join(format!("wa1-catalog-{}", uniq())),
        "m",
    );
    let cli_list = machine.ah_ok(
        &std::env::temp_dir(),
        Some(&bob),
        &[
            "workspace",
            "list",
            "--format",
            "json",
            "--remote-server",
            &server.base_url,
        ],
        &mut log,
    );
    let cli_listed: Vec<Workspace> = serde_json::from_str(&cli_list).expect("CLI list JSON");
    server.stop().await;

    let mut expected_same = vec![team_a.clone(), team_b.clone()];
    expected_same.sort();
    assert_eq!(same_name, expected_same, "vacuity: one `shared` per team");
    assert!(a.id.starts_with("ws_") && b.id.starts_with("ws_") && a.id != b.id);
    assert_eq!(a.team_id.as_deref(), Some(team_a.as_str()));
    assert_eq!(b.team_id.as_deref(), Some(team_b.as_str()));
    assert_eq!(a.enrollment.state, WorkspaceEnrollmentState::None);
    assert_eq!(refusal_status(&duplicate), 409, "{duplicate}");
    let mut expected_a = vec![a.id.clone(), other.id.clone()];
    expected_a.sort();
    let mut got_a = ids(&listed_a);
    got_a.sort();
    assert_eq!(got_a, expected_a, "team A lists exactly its workspaces");
    let mut got_a_viewer = ids(&listed_a_viewer);
    got_a_viewer.sort();
    assert_eq!(
        got_a_viewer, expected_a,
        "every member of team A sees the same list"
    );
    assert_eq!(
        ids(&listed_b),
        vec![b.id.clone()],
        "team B lists exactly its workspace"
    );
    assert_eq!(
        ids(&cli_listed),
        vec![b.id.clone()],
        "`ah workspace list` is team-scoped"
    );
    assert_eq!(read_a, a, "the owning team reads the workspace as created");
    assert_eq!(
        read_a_viewer, a,
        "control: another member of the owning team reads it"
    );
    assert_eq!(refusal_status(&read_by_b), 404, "{read_by_b}");
}

/// WA2b: a workspace names its project materializer when it is enrolled, the
/// hosted server records it under its forced row-level security and the request
/// login's column grant (`source_materializer`), the catalog answers it, and a
/// later enrollment that names none clears it. The real `ah workspace enroll
/// --materializer`, the real REST client and the real hosted PostgreSQL.
/// @tag wa2b
/// @tag e2e
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa2b_hosted_enrollment_records_the_materializer_it_names() {
    use ah_rest_api_contract::{EnrollWorkspaceRequest, WorkspaceSourceRef};

    let mut log = FailureLog::new(
        "wa1-catalog",
        "e2e_wa2b_hosted_enrollment_records_the_materializer_it_names",
    );
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("materializer-org").await;
    let team = server.create_team(&org, "team").await;
    let admin = server.member("admin", &org, &team, "team_admin").await;
    let (fixture, revision) = relaxing_workspace();
    let checkout = fixture.root.clone();
    let machine = Machine::new(&fixture.base, "dev");

    // The CLI refuses a malformed id before it reaches the server.
    let malformed = machine.ah(
        &checkout,
        Some(&admin),
        &[
            "workspace",
            "enroll",
            "--materializer",
            "Not An Id",
            "--remote-server",
            &server.base_url,
        ],
        &mut log,
    );
    assert!(
        !malformed.status.success(),
        "a malformed materializer id is refused"
    );
    assert!(
        declared_identity(&checkout).is_none(),
        "a refused enrollment changes nothing"
    );

    machine.ah_ok(
        &checkout,
        Some(&admin),
        &[
            "workspace",
            "enroll",
            "--materializer",
            "reprobuild",
            "--remote-server",
            &server.base_url,
        ],
        &mut log,
    );
    let (uid, _) = declared_identity(&checkout).expect("enroll writes the identity");
    let recorded = |uid: String| {
        let seed = server.seed.clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT source_materializer FROM workspaces WHERE uid = $1",
            )
            .bind(uid)
            .fetch_one(&seed)
            .await
            .expect("read the recorded materializer")
        }
    };
    let in_database = recorded(uid.clone()).await;
    let answered = server.client(&admin).get_workspace(&uid).await.expect("read the workspace");
    let source = answered.enrollment.source.clone().expect("an enrolled workspace has a source");

    // The server refuses an id that is not one, whoever asks.
    let bad = server
        .client(&admin)
        .enroll_workspace(
            &uid,
            &EnrollWorkspaceRequest {
                name: "ws".to_string(),
                source: WorkspaceSourceRef {
                    kind: "root".to_string(),
                    repository: Some(".".to_string()),
                    path: Some(WORKSPACE_FILE_PATH.to_string()),
                    materializer: Some("Not An Id".to_string()),
                },
                revision: Some(revision.clone()),
            },
        )
        .await
        .expect_err("a malformed materializer id is refused by the server");
    // A later enrollment that names none clears the choice.
    server
        .client(&admin)
        .enroll_workspace(
            &uid,
            &EnrollWorkspaceRequest {
                name: "ws".to_string(),
                source: WorkspaceSourceRef {
                    kind: "root".to_string(),
                    repository: Some(".".to_string()),
                    path: Some(WORKSPACE_FILE_PATH.to_string()),
                    materializer: None,
                },
                revision: Some(revision),
            },
        )
        .await
        .expect("enroll again without a materializer");
    let cleared = recorded(uid.clone()).await;
    server.stop().await;

    assert_eq!(
        in_database.as_deref(),
        Some("reprobuild"),
        "the column holds the named id"
    );
    assert_eq!(
        source.materializer.as_deref(),
        Some("reprobuild"),
        "the catalog answers the materializer the workspace names"
    );
    assert_eq!(refusal_status(&bad), 400, "{bad}");
    assert_eq!(
        cleared, None,
        "a later enrollment replaces the named materializer"
    );
}

/// A workspace checkout whose root source commits a workspace file that sets
/// keys restricted to configured tiers; returns the fixture and the commit.
fn relaxing_workspace() -> (WorkspaceFixture, String) {
    let fixture = WorkspaceFixture::builder().build().expect("fixture");
    let revision = fixture
        .commit_files(
            &fixture.root,
            &[(WORKSPACE_FILE_PATH, RELAXING_KEYS)],
            "workspace configuration",
        )
        .expect("commit the workspace file");
    (fixture, revision)
}

/// Real server. A team member without workspace-administration permission
/// cannot enroll (nor unenroll). After `ah workspace unenroll` the accepted
/// revision loses the configured trust tier, and the tasks and sessions that
/// reference the workspace remain.
///
/// A server named only by the checkout's own configuration (here its workspace
/// file, at a revision the server did enroll) is never asked to vouch for an
/// enrollment: on a machine without a record, `ah workspace show` does not
/// refresh the record from it and `ah workspace register` refuses it, so the
/// revision stays untrusted there.
///
/// Negative control: an administrator of the team enrolls the same workspace,
/// and its accepted revision is then trusted; on the other machine, the same
/// server named with `--remote-server` refreshes the record and the revision
/// is trusted.
///
/// Vacuity guard: the member's refusal leaves no catalog row and no identity;
/// the task and session rows are asserted to reference the workspace before
/// the unenrollment.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_enrollment_requires_admin_and_unenroll_revokes() {
    let mut log = FailureLog::new(
        "wa1-catalog",
        "e2e_wa1_enrollment_requires_admin_and_unenroll_revokes",
    );
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("enroll-org").await;
    let team = server.create_team(&org, "team").await;
    let admin = server.member("admin", &org, &team, "team_admin").await;
    let member = server.member("member", &org, &team, "member").await;
    let (fixture, revision) = relaxing_workspace();
    let checkout = fixture.root.clone();
    let machine = Machine::new(&fixture.base, "dev");
    let remote = ["--remote-server", server.base_url.as_str()];
    let with_remote = |args: &[&'static str]| -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string())
            .chain(remote.iter().map(|arg| arg.to_string()))
            .collect()
    };
    let run = |principal: &Principal, args: &[&'static str], log: &mut FailureLog| {
        let args = with_remote(args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        machine.ah(&checkout, Some(principal), &args, log)
    };
    let shown_trust = |principal: &Principal, log: &mut FailureLog| {
        let output = run(principal, &["workspace", "show"], log);
        assert!(output.status.success(), "ah workspace show failed");
        reported_trust(&String::from_utf8_lossy(&output.stdout))
    };

    // A member without workspace-administration permission.
    let trust_before = shown_trust(&member, &mut log);
    let refused = run(&member, &["workspace", "enroll"], &mut log);
    let refused_stderr = String::from_utf8_lossy(&refused.stderr).into_owned();
    let identity_after_refusal = declared_identity(&checkout);
    let rows_after_refusal: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workspaces")
        .fetch_one(&server.seed)
        .await
        .expect("count catalog rows");
    let trust_after_refusal = shown_trust(&member, &mut log);

    // Negative control: an administrator of the same team enrolls it.
    let enrolled = run(&admin, &["workspace", "enroll"], &mut log);
    let enrolled_stdout = String::from_utf8_lossy(&enrolled.stdout).into_owned();
    let (uid, provisional) = declared_identity(&checkout).expect("enroll writes the identity");
    let rows_after_enroll = server.catalog_rows(&uid).await;
    let trust_enrolled = shown_trust(&admin, &mut log);
    // The member's view of the same machine's record agrees: trust belongs to
    // the revision, not to who looks.
    let trust_enrolled_member = shown_trust(&member, &mut log);

    // A copy of the checkout whose own workspace file names the server, enrolled
    // there at that revision by the administrator on a third machine; then a
    // fresh machine that has no record of it.
    let named_copy = fixture.base.join("named-server-copy");
    let copied = Command::new("cp")
        .arg("-a")
        .arg(&checkout)
        .arg(&named_copy)
        .status()
        .expect("copy the checkout");
    assert!(copied.success(), "cp -a failed");
    let naming_file = format!("remote-server = \"{}\"\n{RELAXING_KEYS}", server.base_url);
    let named_revision = fixture
        .commit_files(
            &named_copy,
            &[(WORKSPACE_FILE_PATH, naming_file.as_str())],
            "the workspace file names the server",
        )
        .expect("commit the server-naming workspace file");
    let enroller = Machine::new(&fixture.base, "enroller");
    let named_enroll = enroller.ah_ok(
        &named_copy,
        Some(&admin),
        &[
            "workspace",
            "enroll",
            "--new",
            "--remote-server",
            &server.base_url,
        ],
        &mut log,
    );
    let other_machine = Machine::new(&fixture.base, "other");
    let named_show =
        other_machine.ah_ok(&named_copy, Some(&admin), &["workspace", "show"], &mut log);
    let named_register = other_machine.ah(
        &named_copy,
        Some(&admin),
        &["workspace", "register"],
        &mut log,
    );
    let named_register_stderr = String::from_utf8_lossy(&named_register.stderr).into_owned();
    let named_trust_after_register = reported_trust(&other_machine.ah_ok(
        &named_copy,
        Some(&admin),
        &["workspace", "show"],
        &mut log,
    ));
    // Control: the user names the same server.
    let user_named_trust = reported_trust(&other_machine.ah_ok(
        &named_copy,
        Some(&admin),
        &["workspace", "show", "--remote-server", &server.base_url],
        &mut log,
    ));

    let member_unenroll = run(&member, &["workspace", "unenroll"], &mut log);
    let member_unenroll_stderr = String::from_utf8_lossy(&member_unenroll.stderr).into_owned();
    let trust_after_member_unenroll = shown_trust(&admin, &mut log);

    // History that references the workspace: a task by its path and a session
    // by the catalog row.
    let workspace_row: i64 = sqlx::query_scalar("SELECT id FROM workspaces WHERE uid = $1")
        .bind(&uid)
        .fetch_one(&server.seed)
        .await
        .expect("catalog row id");
    let task_id = format!("wa1-task-{}", uniq());
    let session_id = format!("wa1-session-{}", uniq());
    sqlx::query(
        "INSERT INTO tasks (id, org_id, team_id, prompt, status, workspace_path) \
         VALUES ($1, $2::uuid, $3, 'history', 'completed', $4)",
    )
    .bind(&task_id)
    .bind(&org)
    .bind(&team)
    .bind(checkout.display().to_string())
    .execute(&server.seed)
    .await
    .expect("seed a task that references the workspace");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, task_id, workspace_id, status, started_at) \
         VALUES ($1, $2::uuid, $3, $4, $5, 'completed', now()::text)",
    )
    .bind(&session_id)
    .bind(&org)
    .bind(&team)
    .bind(&task_id)
    .bind(workspace_row)
    .execute(&server.seed)
    .await
    .expect("seed a session that references the workspace");
    let history = |label: &'static str| {
        let seed = server.seed.clone();
        let task_id = task_id.clone();
        let session_id = session_id.clone();
        async move {
            let tasks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE id = $1")
                .bind(&task_id)
                .fetch_one(&seed)
                .await
                .expect("count tasks");
            let sessions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sessions WHERE id = $1 AND workspace_id = $2",
            )
            .bind(&session_id)
            .bind(workspace_row)
            .fetch_one(&seed)
            .await
            .expect("count sessions");
            format!("{label}: tasks={tasks} sessions={sessions}")
        }
    };
    let history_before = history("before").await;

    let unenrolled = run(&admin, &["workspace", "unenroll"], &mut log);
    let rows_after_unenroll = server.catalog_rows(&uid).await;
    let trust_after_unenroll = shown_trust(&admin, &mut log);
    let identity_after_unenroll = declared_identity(&checkout);
    let history_after = history("after").await;
    server.stop().await;

    assert!(!refused.status.success(), "a member must not enroll");
    assert!(
        refused_stderr.contains("workspace-administration permission"),
        "the refusal names the missing permission: {refused_stderr}"
    );
    assert_eq!(
        identity_after_refusal, None,
        "a refused enrollment writes no identity"
    );
    assert_eq!(
        rows_after_refusal, 0,
        "a refused enrollment registers nothing"
    );
    assert_eq!(trust_before, "untrusted");
    assert_eq!(trust_after_refusal, "untrusted");

    assert!(
        enrolled.status.success(),
        "the administrator enrolls: {}",
        String::from_utf8_lossy(&enrolled.stderr)
    );
    assert!(enrolled_stdout.contains(&revision), "{enrolled_stdout}");
    assert!(!provisional, "a server enrollment is not provisional");
    assert_eq!(
        rows_after_enroll,
        vec![format!("{team}:enrolled:{revision}")]
    );
    assert_eq!(
        trust_enrolled, "configured",
        "the enrolled revision is trusted"
    );
    assert_eq!(trust_enrolled_member, "configured");
    assert!(
        named_enroll.contains(&named_revision),
        "vacuity: the server enrolled the server-naming revision:\n{named_enroll}"
    );
    assert!(
        named_show.contains("not asked") && named_show.contains("workspace-file scope"),
        "a server the checkout names is not asked:\n{named_show}"
    );
    assert_eq!(
        reported_trust(&named_show),
        "untrusted",
        "a server the checkout names does not make the revision trusted"
    );
    assert!(
        !named_register.status.success()
            && named_register_stderr.contains("named by the checkout's own configuration"),
        "register refuses a server the checkout names: {named_register_stderr}"
    );
    assert_eq!(named_trust_after_register, "untrusted");
    assert_eq!(
        user_named_trust, "configured",
        "control: the same server named by the user refreshes the record"
    );
    assert!(
        !member_unenroll.status.success(),
        "a member must not unenroll"
    );
    assert!(
        member_unenroll_stderr.contains("workspace-administration permission"),
        "{member_unenroll_stderr}"
    );
    assert_eq!(
        trust_after_member_unenroll, "configured",
        "a refused unenroll changes nothing"
    );

    assert_eq!(
        history_before, "before: tasks=1 sessions=1",
        "vacuity: history references it"
    );
    assert!(
        unenrolled.status.success(),
        "the administrator unenrolls: {}",
        String::from_utf8_lossy(&unenrolled.stderr)
    );
    assert_eq!(
        rows_after_unenroll,
        vec![format!("{team}:unenrolled:{revision}")],
        "unenrolling keeps the row and the accepted revision as history"
    );
    assert_eq!(
        trust_after_unenroll, "untrusted",
        "the accepted revision loses its trust"
    );
    assert_eq!(
        identity_after_unenroll,
        Some((uid.clone(), false)),
        "the identity remains"
    );
    assert_eq!(
        history_after, "after: tasks=1 sessions=1",
        "tasks and sessions remain"
    );
}

/// Real server. Offline enrollment registers with its provisional ID. A second
/// team registering the same ID — in the same organization or another — is
/// refused and told to use `--new`; a copy registering with the same team is
/// the same workspace.
///
/// Vacuity guard: before registration the provisional ID is in no catalog, and
/// it is asserted to be the same ID in every copy.
///
/// Negative control: the refused team's `ah workspace enroll --new` — the
/// remedy the refusal names — enrolls the copy under a new identity.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_offline_enrollment_reconciles_on_registration() {
    let mut log = FailureLog::new(
        "wa1-catalog",
        "e2e_wa1_offline_enrollment_reconciles_on_registration",
    );
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("register-org").await;
    let team_a = server.create_team(&org, "team-a").await;
    let team_b = server.create_team(&org, "team-b").await;
    let other_org = server.create_org("other-org").await;
    let team_c = server.create_team(&other_org, "team-c").await;
    let alice = server.member("alice", &org, &team_a, "team_admin").await;
    let ada = server.member("ada", &org, &team_a, "team_admin").await;
    let bob = server.member("bob", &org, &team_b, "team_admin").await;
    let carol = server.member("carol", &other_org, &team_c, "team_admin").await;
    let (fixture, revision) = relaxing_workspace();
    let original = fixture.root.clone();

    // Offline enrollment on machine 1, with no server configured.
    let machine1 = Machine::new(&fixture.base, "one");
    machine1.ah_ok(&original, None, &["workspace", "enroll"], &mut log);
    let (uid, provisional) = declared_identity(&original).expect("offline identity");
    let offline_trust =
        reported_trust(&machine1.ah_ok(&original, None, &["workspace", "show"], &mut log));
    let catalog_before = server.catalog_rows(&uid).await;

    // Offline copies of the enrolled checkout (another clone, a prepared
    // baseline), each on its own machine.
    let copy = |name: &str| -> PathBuf {
        let dest = fixture.base.join(format!("copies-{name}")).join("workspace");
        std::fs::create_dir_all(dest.parent().expect("parent")).expect("copy parent");
        let status = Command::new("cp")
            .arg("-a")
            .arg(&original)
            .arg(&dest)
            .status()
            .expect("copy the checkout");
        assert!(status.success(), "cp -a failed");
        dest
    };
    let copy_a = copy("a");
    let copy_b = copy("b");
    let copy_c = copy("c");
    let copy_ids: Vec<Option<(String, bool)>> =
        [&copy_a, &copy_b, &copy_c].iter().map(|path| declared_identity(path)).collect();

    let remote = server.base_url.clone();
    let register = |machine: &Machine, cwd: &Path, who: &Principal, log: &mut FailureLog| {
        machine.ah(
            cwd,
            Some(who),
            &["workspace", "register", "--remote-server", &remote],
            log,
        )
    };

    // Registration adopts the provisional ID unchanged.
    let registered = register(&machine1, &original, &alice, &mut log);
    let after_register = declared_identity(&original);
    let catalog_registered = server.catalog_rows(&uid).await;
    let registered_trust = reported_trust(&machine1.ah_ok(
        &original,
        Some(&alice),
        &["workspace", "show", "--remote-server", &remote],
        &mut log,
    ));

    // A copy registering with the same team is the same workspace.
    let machine2 = Machine::new(&fixture.base, "two");
    let same_team = register(&machine2, &copy_a, &ada, &mut log);
    let catalog_same_team = server.catalog_rows(&uid).await;
    let team_a_list = server.client(&alice).list_workspaces().await.expect("team A lists");

    // Another team of the same organization, and a team of another one.
    let machine3 = Machine::new(&fixture.base, "three");
    let other_team = register(&machine3, &copy_b, &bob, &mut log);
    let machine4 = Machine::new(&fixture.base, "four");
    let other_org_team = register(&machine4, &copy_c, &carol, &mut log);
    let catalog_after_refusals = server.catalog_rows(&uid).await;
    let copy_b_after_refusal = declared_identity(&copy_b);

    // Negative control: the remedy the refusal names.
    let fresh = machine3.ah(
        &copy_b,
        Some(&bob),
        &["workspace", "enroll", "--new", "--remote-server", &remote],
        &mut log,
    );
    let fresh_identity = declared_identity(&copy_b);
    let fresh_rows = match &fresh_identity {
        Some((fresh_uid, _)) => server.catalog_rows(fresh_uid).await,
        None => Vec::new(),
    };
    server.stop().await;

    // Vacuity guard.
    assert!(provisional, "an offline enrollment is provisional");
    assert_eq!(
        offline_trust, "configured",
        "an offline enrollment is trusted on its machine"
    );
    assert!(
        catalog_before.is_empty(),
        "the provisional ID is in no catalog before registration"
    );
    assert_eq!(
        copy_ids,
        vec![Some((uid.clone(), true)); 3],
        "every copy carries the provisional ID"
    );

    assert!(
        registered.status.success(),
        "registration: {}",
        String::from_utf8_lossy(&registered.stderr)
    );
    assert_eq!(
        after_register,
        Some((uid.clone(), false)),
        "adopted unchanged, flag cleared"
    );
    assert_eq!(
        catalog_registered,
        vec![format!("{team_a}:enrolled:{revision}")]
    );
    assert_eq!(
        registered_trust, "configured",
        "the registered enrollment stays trusted"
    );

    assert!(
        same_team.status.success(),
        "a copy registering with the same team: {}",
        String::from_utf8_lossy(&same_team.stderr)
    );
    assert_eq!(
        catalog_same_team,
        vec![format!("{team_a}:enrolled:{revision}")],
        "the copy is the same workspace: still one row"
    );
    assert_eq!(ids(&team_a_list), vec![uid.clone()]);

    for (label, refused) in [("same org", &other_team), ("another org", &other_org_team)] {
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success(),
            "{label}: another team must be refused"
        );
        assert!(
            stderr.contains("409") && stderr.contains("ah workspace enroll --new"),
            "{label}: the refusal tells the user to use --new: {stderr}"
        );
    }
    assert_eq!(
        catalog_after_refusals,
        vec![format!("{team_a}:enrolled:{revision}")],
        "a refused registration never re-binds the workspace"
    );
    assert_eq!(
        copy_b_after_refusal,
        Some((uid.clone(), true)),
        "a refusal writes nothing"
    );

    assert!(
        fresh.status.success(),
        "enroll --new: {}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    let (fresh_uid, fresh_provisional) = fresh_identity.expect("a new identity");
    assert_ne!(fresh_uid, uid, "--new mints a new identity");
    assert!(!fresh_provisional);
    assert_eq!(fresh_rows, vec![format!("{team_b}:enrolled:{revision}")]);
}

/// Every workspace-deleted event the server published so far, by identity.
fn drain_deleted_events(
    events: &mut tokio::sync::broadcast::Receiver<ah_rest_server::workspace_events::WorkspaceEvent>,
) -> Vec<String> {
    let mut deleted = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            ah_rest_server::workspace_events::WorkspaceEvent::Deleted { workspace_id, .. } => {
                deleted.push(workspace_id);
            }
        }
    }
    deleted
}

/// The integer catalog id of workspace `uid`, read as the database owner.
async fn catalog_id(seed: &AnyPool, uid: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM workspaces WHERE uid = $1")
        .bind(uid)
        .fetch_one(seed)
        .await
        .unwrap_or_else(|error| panic!("catalog id of {uid}: {error}"))
}

/// Real server. A workspace deleted through the catalog API, and through
/// `ah workspace delete` for a registered workspace, is no longer read or
/// listed; a subscriber to workspace-deleted events observes each deleted ID
/// exactly once; the task and session that referenced the deleted workspace
/// remain, the session now naming it by identity; and its integer id is never
/// issued again. A provisional workspace is deleted from this machine's record
/// alone, and `--clean` removes `.ah/` and `.ah-workspace`.
///
/// Negative control: a member of the owning team without
/// workspace-administration permission, and an administrator of another team,
/// cannot delete the workspace (through the API or `ah workspace delete`), and
/// no event is published for a refused deletion.
///
/// Vacuity guard: the workspaces are listed, the history rows reference the
/// workspace, and the CLI's workspace is recorded on the machine before the
/// deletions.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_catalog_api_delete() {
    let mut log = FailureLog::new("wa1-catalog", "e2e_wa1_catalog_api_delete");
    let server = HostedServer::start(&log_dir()).await;
    let mut events = server.events.subscribe();
    let org = server.create_org("delete-org").await;
    let team = server.create_team(&org, "team").await;
    let other_team = server.create_team(&org, "other-team").await;
    let admin = server.member("admin", &org, &team, "team_admin").await;
    let member = server.member("member", &org, &team, "member").await;
    let outsider = server.member("outsider", &org, &other_team, "team_admin").await;

    // --- Through the catalog API ---------------------------------------------
    let doomed = server
        .client(&admin)
        .create_workspace(&CreateWorkspaceRequest {
            name: "doomed".to_string(),
        })
        .await
        .expect("the administrator creates a workspace");
    let doomed_row = catalog_id(&server.seed, &doomed.id).await;
    let task_id = format!("wa1-delete-task-{}", uniq());
    let session_id = format!("wa1-delete-session-{}", uniq());
    sqlx::query(
        "INSERT INTO tasks (id, org_id, team_id, prompt, status, workspace_path, workspace_uid) \
         VALUES ($1, $2::uuid, $3, 'history', 'completed', '/history/checkout', $4)",
    )
    .bind(&task_id)
    .bind(&org)
    .bind(&team)
    .bind(&doomed.id)
    .execute(&server.seed)
    .await
    .expect("seed a task that references the workspace");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, task_id, workspace_id, status, started_at) \
         VALUES ($1, $2::uuid, $3, $4, $5, 'completed', now()::text)",
    )
    .bind(&session_id)
    .bind(&org)
    .bind(&team)
    .bind(&task_id)
    .bind(doomed_row)
    .execute(&server.seed)
    .await
    .expect("seed a session that references the workspace by its catalog row");
    let history = |label: &'static str| {
        let seed = server.seed.clone();
        let task_id = task_id.clone();
        let session_id = session_id.clone();
        async move {
            let task: (String, Option<String>) =
                sqlx::query_as("SELECT workspace_path, workspace_uid FROM tasks WHERE id = $1")
                    .bind(&task_id)
                    .fetch_one(&seed)
                    .await
                    .expect("read the task");
            let session: (Option<i64>, Option<String>) = sqlx::query_as(
                "SELECT CAST(workspace_id AS BIGINT), workspace_uid FROM sessions WHERE id = $1",
            )
            .bind(&session_id)
            .fetch_one(&seed)
            .await
            .expect("read the session");
            format!("{label}: task={task:?} session={session:?}")
        }
    };
    let history_before = history("before").await;
    let listed_before = ids(&server.client(&admin).list_workspaces().await.expect("list"));

    let member_refused = server
        .client(&member)
        .delete_workspace(&doomed.id)
        .await
        .expect_err("a member without workspace-administration permission must be refused");
    let outsider_refused = server
        .client(&outsider)
        .delete_workspace(&doomed.id)
        .await
        .expect_err("another team's administrator must be refused");
    let events_after_refusals = drain_deleted_events(&mut events);
    let listed_after_refusals = ids(&server.client(&admin).list_workspaces().await.expect("list"));

    let deleted = server
        .client(&admin)
        .delete_workspace(&doomed.id)
        .await
        .expect("the administrator deletes the workspace");
    let read_after = server
        .client(&admin)
        .get_workspace(&doomed.id)
        .await
        .expect_err("a deleted workspace is not read");
    let listed_after = ids(&server.client(&admin).list_workspaces().await.expect("list"));
    let deleted_again = server
        .client(&admin)
        .delete_workspace(&doomed.id)
        .await
        .expect_err("a deleted workspace cannot be deleted twice");
    let events_after_api = drain_deleted_events(&mut events);
    let history_after = history("after").await;

    // --- Through `ah workspace delete`, for a registered workspace -------------
    let (fixture, _revision) = relaxing_workspace();
    let checkout = fixture.root.clone();
    let machine = Machine::new(&fixture.base, "dev");
    let remote = server.base_url.clone();
    machine.ah_ok(
        &checkout,
        Some(&admin),
        &["workspace", "enroll", "--remote-server", &remote],
        &mut log,
    );
    let (registered, _) = declared_identity(&checkout).expect("enroll writes the identity");
    let registered_row = catalog_id(&server.seed, &registered).await;
    let local_ids = |log: &mut FailureLog| -> Vec<String> {
        let out = machine.ah_ok(
            &checkout,
            None,
            &["workspace", "list", "--format", "json"],
            log,
        );
        let entries: Vec<Workspace> = serde_json::from_str(&out).expect("local list JSON");
        ids(&entries)
    };
    let local_before = local_ids(&mut log);
    let member_cli = machine.ah(
        &checkout,
        Some(&member),
        &["workspace", "delete", "--remote-server", &remote],
        &mut log,
    );
    let member_cli_stderr = String::from_utf8_lossy(&member_cli.stderr).into_owned();
    let cli_deleted = machine.ah(
        &checkout,
        Some(&admin),
        &["workspace", "delete", "--remote-server", &remote],
        &mut log,
    );
    let cli_read_after = server
        .client(&admin)
        .get_workspace(&registered)
        .await
        .expect_err("the workspace `ah workspace delete` deleted is not read");
    let local_after = local_ids(&mut log);
    let identity_after = declared_identity(&checkout);
    let events_after_cli = drain_deleted_events(&mut events);

    // --- A provisional workspace, with --clean ---------------------------------
    let (offline_fixture, _) = relaxing_workspace();
    let offline = offline_fixture.root.clone();
    let offline_machine = Machine::new(&offline_fixture.base, "offline");
    offline_machine.ah_ok(&offline, None, &["workspace", "enroll"], &mut log);
    let (provisional, is_provisional) =
        declared_identity(&offline).expect("an offline enrollment writes the identity");
    std::fs::create_dir_all(offline.join(".ah/memory")).expect("workspace runtime state");
    let cleaned = offline_machine.ah(
        &offline,
        None,
        &["workspace", "delete", "--clean"],
        &mut log,
    );
    let offline_list = offline_machine.ah_ok(
        &offline,
        None,
        &["workspace", "list", "--format", "json"],
        &mut log,
    );
    let offline_entries: Vec<Workspace> =
        serde_json::from_str(&offline_list).expect("offline list JSON");
    let events_after_offline = drain_deleted_events(&mut events);

    // A workspace created after the deletions gets a fresh id.
    let next = server
        .client(&admin)
        .create_workspace(&CreateWorkspaceRequest {
            name: "next".to_string(),
        })
        .await
        .expect("create another workspace");
    let next_row = catalog_id(&server.seed, &next.id).await;
    server.stop().await;

    // Vacuity guard.
    assert!(listed_before.contains(&doomed.id), "vacuity: listed before");
    assert_eq!(
        history_before,
        format!(
            "before: task=(\"/history/checkout\", Some({:?})) session=(Some({doomed_row}), None)",
            doomed.id
        ),
        "vacuity: the history references the workspace"
    );
    assert!(
        local_before.contains(&registered),
        "vacuity: the CLI's workspace is recorded on the machine"
    );

    // Negative control: refused deletions change nothing and publish nothing.
    assert_eq!(refusal_status(&member_refused), 403, "{member_refused}");
    assert_eq!(refusal_status(&outsider_refused), 404, "{outsider_refused}");
    assert!(
        events_after_refusals.is_empty(),
        "{events_after_refusals:?}"
    );
    assert!(listed_after_refusals.contains(&doomed.id));
    assert!(
        !member_cli.status.success(),
        "a member must not delete through the CLI"
    );
    assert!(
        member_cli_stderr.contains("workspace-administration permission"),
        "the refusal names the missing permission: {member_cli_stderr}"
    );

    // Deleted through the API.
    assert_eq!(deleted.id, doomed.id);
    assert_eq!(refusal_status(&read_after), 404, "{read_after}");
    assert!(!listed_after.contains(&doomed.id), "{listed_after:?}");
    assert_eq!(refusal_status(&deleted_again), 404, "{deleted_again}");
    assert_eq!(
        events_after_api,
        vec![doomed.id.clone()],
        "a subscriber observes the deleted ID exactly once"
    );
    assert_eq!(
        history_after,
        format!(
            "after: task=(\"/history/checkout\", Some({:?})) session=(None, Some({:?}))",
            doomed.id, doomed.id
        ),
        "the task and session remain; the session names the workspace by identity"
    );

    // Deleted through `ah workspace delete`.
    assert!(
        cli_deleted.status.success(),
        "ah workspace delete: {}",
        String::from_utf8_lossy(&cli_deleted.stderr)
    );
    assert_eq!(refusal_status(&cli_read_after), 404, "{cli_read_after}");
    assert!(
        !local_after.contains(&registered),
        "this machine's record goes too: {local_after:?}"
    );
    assert_eq!(
        identity_after.map(|(uid, _)| uid),
        Some(registered.clone()),
        "without --clean no file is touched"
    );
    assert_eq!(events_after_cli, vec![registered.clone()]);

    // A provisional workspace, cleaned.
    assert!(
        is_provisional,
        "vacuity: an offline enrollment is provisional"
    );
    assert!(
        cleaned.status.success(),
        "ah workspace delete --clean: {}",
        String::from_utf8_lossy(&cleaned.stderr)
    );
    assert!(
        !ids(&offline_entries).contains(&provisional),
        "the provisional record is deleted"
    );
    assert!(
        !offline.join(".ah-workspace").exists(),
        "--clean removes .ah-workspace"
    );
    assert!(!offline.join(".ah").exists(), "--clean removes .ah/");
    assert!(
        events_after_offline.is_empty(),
        "a provisional workspace was never in the server's catalog"
    );

    // Ids are never reused.
    assert!(
        next_row > doomed_row.max(registered_row),
        "a new workspace must not reuse a deleted id ({next_row} after {doomed_row} and \
         {registered_row})"
    );
}

/// A workspace checkout committing `files`; returns the fixture.
fn workspace_with(files: &[(&str, &str)]) -> WorkspaceFixture {
    let fixture = WorkspaceFixture::builder().build().expect("fixture");
    fixture
        .commit_files(&fixture.root, files, "workspace configuration")
        .expect("commit the files");
    fixture
}

/// Real server and CLI. A DB workspace value set through the configuration API
/// (`PUT /api/v1/extensions/defaults` at the workspace scope, keyed by the
/// workspace's identity) appears in a session's resolved configuration
/// (`GET /api/v1/sessions/{id}/configuration`, the resolution the server's
/// Extensions consumption reads) and in `ah config --explain` with its
/// `db-workspace` origin, when the invoking user names the server.
///
/// Negative control: the value set for another workspace does not appear in
/// either; and a server named only by the checkout's own configuration is not
/// asked, so the value does not appear there.
///
/// Vacuity guard: both values are asserted to be stored, each keyed by its own
/// workspace's identity, and each session to record its workspace.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_db_workspace_scope_reaches_sessions() {
    let mut log = FailureLog::new("wa1-catalog", "e2e_wa1_db_workspace_scope_reaches_sessions");
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("scope-org").await;
    let team = server.create_team(&org, "team").await;
    // An organization administrator (the extras defaults are admin-gated) who
    // administers the team's workspaces.
    let admin = server.member_with_org_role("admin", &org, &team, "team_admin", "admin").await;
    let remote = server.base_url.clone();

    let fixture_a = workspace_with(&[("README.md", "a\n")]);
    let fixture_b = workspace_with(&[("README.md", "b\n")]);
    let machine = Machine::new(&fixture_a.base, "dev");
    for (checkout, name) in [(&fixture_a.root, "alpha"), (&fixture_b.root, "beta")] {
        machine.ah_ok(
            checkout,
            Some(&admin),
            &[
                "workspace",
                "enroll",
                "--name",
                name,
                "--remote-server",
                &remote,
            ],
            &mut log,
        );
    }
    let (uid_a, _) = declared_identity(&fixture_a.root).expect("identity a");
    let (uid_b, _) = declared_identity(&fixture_b.root).expect("identity b");

    // The values, through the configuration API.
    for (uid, extra) in [(&uid_a, "wa1-probe-a"), (&uid_b, "wa1-probe-b")] {
        server
            .client(&admin)
            .set_extra_defaults(&ah_rest_api_contract::SetExtensionDefaultsRequest {
                scope: ah_rest_api_contract::ExtensionOptionsScope::Workspace,
                workspace_id: Some(uid.clone()),
                repo_id: None,
                add: vec![ah_rest_api_contract::ExtensionsWithEntry {
                    name: extra.to_string(),
                    version: None,
                    options: None,
                }],
                remove: Vec::new(),
            })
            .await
            .unwrap_or_else(|error| panic!("set the DB workspace value of {uid}: {error}"));
    }
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT scope_key || ':' || CAST(document AS TEXT) FROM config_fragments \
         WHERE scope = 'workspace' AND CAST(org_id AS TEXT) = $1 ORDER BY scope_key",
    )
    .bind(&org)
    .fetch_all(&server.seed)
    .await
    .expect("read the stored DB workspace values");

    // A session of each workspace.
    let mut sessions = Vec::new();
    for uid in [&uid_a, &uid_b] {
        let task_id = format!("wa1-scope-task-{}", uniq());
        let session_id = format!("wa1-scope-session-{}", uniq());
        sqlx::query(
            "INSERT INTO tasks (id, org_id, team_id, prompt, status, workspace_uid) \
             VALUES ($1, $2::uuid, $3, 'scope', 'completed', $4)",
        )
        .bind(&task_id)
        .bind(&org)
        .bind(&team)
        .bind(uid)
        .execute(&server.seed)
        .await
        .expect("seed a task of the workspace");
        sqlx::query(
            "INSERT INTO sessions (id, org_id, team_id, task_id, workspace_uid, status, started_at) \
             VALUES ($1, $2::uuid, $3, $4, $5, 'completed', now()::text)",
        )
        .bind(&session_id)
        .bind(&org)
        .bind(&team)
        .bind(&task_id)
        .bind(uid)
        .execute(&server.seed)
        .await
        .expect("seed a session of the workspace");
        sessions.push(session_id);
    }
    let mut resolved = Vec::new();
    for session_id in &sessions {
        resolved.push(
            server
                .client(&admin)
                .get_session_configuration(session_id)
                .await
                .unwrap_or_else(|error| panic!("resolve session {session_id}: {error}")),
        );
    }

    // `ah config --explain` in each checkout, with the server the user named.
    let user_named = [("AH_REMOTE_SERVER", remote.as_str())];
    let explain = |checkout: &Path, key: &str, env: &[(&str, &str)], log: &mut FailureLog| {
        let output = machine.ah_with_env(
            checkout,
            Some(&admin),
            &["config", key, "--explain"],
            env,
            log,
        );
        assert!(
            output.status.success(),
            "ah config {key} --explain: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let explain_a = explain(
        &fixture_a.root,
        "extensions.wa1-probe-a.enabled",
        &user_named,
        &mut log,
    );
    let explain_a_other = explain(
        &fixture_a.root,
        "extensions.wa1-probe-b.enabled",
        &user_named,
        &mut log,
    );
    let explain_b = explain(
        &fixture_b.root,
        "extensions.wa1-probe-b.enabled",
        &user_named,
        &mut log,
    );

    // The checkout names the server itself (its repository scope): not asked.
    let named_by_checkout = fixture_a.base.join("named-by-checkout");
    let copied = Command::new("cp")
        .arg("-a")
        .arg(&fixture_a.root)
        .arg(&named_by_checkout)
        .status()
        .expect("copy the checkout");
    assert!(copied.success(), "cp -a failed");
    std::fs::create_dir_all(named_by_checkout.join(".agents")).expect(".agents");
    std::fs::write(
        named_by_checkout.join(".agents/config.toml"),
        format!("remote-server = \"{remote}\"\n"),
    )
    .expect("the checkout names the server");
    let explain_named = explain(
        &named_by_checkout,
        "extensions.wa1-probe-a.enabled",
        &[],
        &mut log,
    );
    let explain_named_layers = machine.ah_ok(
        &named_by_checkout,
        Some(&admin),
        &["config", "--explain"],
        &mut log,
    );
    server.stop().await;

    // Vacuity guard.
    assert_eq!(
        stored.len(),
        2,
        "vacuity: one DB workspace value per workspace: {stored:?}"
    );
    assert!(
        stored
            .iter()
            .any(|row| row.starts_with(&format!("{uid_a}:")) && row.contains("wa1-probe-a"))
            && stored
                .iter()
                .any(|row| row.starts_with(&format!("{uid_b}:")) && row.contains("wa1-probe-b")),
        "vacuity: each value is keyed by its workspace's identity: {stored:?}"
    );
    assert_eq!(resolved[0].workspace_id.as_deref(), Some(uid_a.as_str()));
    assert_eq!(resolved[1].workspace_id.as_deref(), Some(uid_b.as_str()));

    // The session's resolved configuration.
    let enabled = |configuration: &ah_rest_api_contract::SessionConfiguration, extra: &str| {
        configuration
            .document
            .pointer(&format!("/extensions/{extra}/enabled"))
            .and_then(serde_json::Value::as_bool)
    };
    let key_a = "extensions.wa1-probe-a.enabled";
    let key_b = "extensions.wa1-probe-b.enabled";
    assert_eq!(
        enabled(&resolved[0], "wa1-probe-a"),
        Some(true),
        "{:?}",
        resolved[0]
    );
    assert_eq!(
        resolved[0].origins.get(key_a).map(String::as_str),
        Some("db-workspace"),
        "{:?}",
        resolved[0].origins
    );
    assert_eq!(
        enabled(&resolved[0], "wa1-probe-b"),
        None,
        "negative control: another workspace's value does not reach the session"
    );
    assert_eq!(enabled(&resolved[1], "wa1-probe-b"), Some(true));
    assert_eq!(
        resolved[1].origins.get(key_b).map(String::as_str),
        Some("db-workspace")
    );
    assert_eq!(enabled(&resolved[1], "wa1-probe-a"), None);

    // `ah config --explain`.
    assert!(
        explain_a.contains("Winning scope: db-workspace")
            && explain_a.contains("Owning fragment: extensions")
            && explain_a.contains(&format!("server {remote}")),
        "the value resolves at the DB workspace scope, from the server:\n{explain_a}"
    );
    assert!(
        explain_a_other.contains("Configuration key 'extensions.wa1-probe-b.enabled' not found"),
        "negative control: another workspace's value does not resolve here:\n{explain_a_other}"
    );
    assert!(
        explain_b.contains("Winning scope: db-workspace"),
        "{explain_b}"
    );
    assert!(
        explain_named.contains("Configuration key 'extensions.wa1-probe-a.enabled' not found"),
        "a server the checkout names is not asked for the layer:\n{explain_named}"
    );
    assert!(
        explain_named_layers.contains("NOT READ")
            && explain_named_layers.contains("named by the checkout"),
        "the layer listing says why:\n{explain_named_layers}"
    );
}

/// Real server. An unenrollment made from one machine reaches another machine
/// through configuration resolution alone: machine B, whose user names the
/// server, trusts the enrolled revision of its copy of the workspace at its
/// next `ah config --explain` and stops trusting it at the first one after
/// machine A unenrolled — without running `ah workspace show` in between.
///
/// Negative control: machine C, whose copy is identical but whose user names
/// no server, never trusts the revision: the trust it gains on B comes from
/// the server's answer, not from the checkout.
///
/// Vacuity guard: machine B has no enrollment record before its first
/// resolution, and the workspace file is the loaded layer in every state.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_unenroll_reaches_other_machines_through_resolution() {
    let mut log = FailureLog::new(
        "wa1-catalog",
        "e2e_wa1_unenroll_reaches_other_machines_through_resolution",
    );
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("live-org").await;
    let team = server.create_team(&org, "team").await;
    let admin = server.member("admin", &org, &team, "team_admin").await;
    let developer = server.member("developer", &org, &team, "member").await;
    let remote = server.base_url.clone();
    let (fixture, revision) = relaxing_workspace();
    let machine_a = Machine::new(&fixture.base, "a");
    machine_a.ah_ok(
        &fixture.root,
        Some(&admin),
        &["workspace", "enroll", "--remote-server", &remote],
        &mut log,
    );
    let copy = fixture.base.join("machine-b-copy");
    let copied = Command::new("cp")
        .arg("-a")
        .arg(&fixture.root)
        .arg(&copy)
        .status()
        .expect("copy the checkout");
    assert!(copied.success(), "cp -a failed");
    let machine_b = Machine::new(&fixture.base, "b");
    let machine_c = Machine::new(&fixture.base, "c");
    let user_named = [("AH_REMOTE_SERVER", remote.as_str())];
    let trust = |machine: &Machine, env: &[(&str, &str)], log: &mut FailureLog| {
        let output =
            machine.ah_with_env(&copy, Some(&developer), &["config", "--explain"], env, log);
        assert!(
            output.status.success(),
            "ah config --explain: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        reported_trust(&String::from_utf8_lossy(&output.stdout))
    };
    let b_record_before = machine_b.home.join("ah/daemon.sqlite").exists();
    let b_before = trust(&machine_b, &user_named, &mut log);
    let c_before = trust(&machine_c, &[], &mut log);

    machine_a.ah_ok(
        &fixture.root,
        Some(&admin),
        &["workspace", "unenroll", "--remote-server", &remote],
        &mut log,
    );
    let b_after = trust(&machine_b, &user_named, &mut log);
    let c_after = trust(&machine_c, &[], &mut log);
    let rows = server.catalog_rows(&declared_identity(&copy).expect("identity").0).await;
    server.stop().await;

    assert!(
        !b_record_before,
        "vacuity: machine B has no enrollment record yet"
    );
    assert_eq!(rows, vec![format!("{team}:unenrolled:{revision}")]);
    assert_eq!(
        b_before, "configured",
        "machine B trusts the enrolled revision the server it named vouches for"
    );
    assert_eq!(
        b_after, "untrusted",
        "machine B's next resolution reflects the unenrollment made on machine A"
    );
    assert_eq!(
        c_before, "untrusted",
        "negative control: no server, no trust"
    );
    assert_eq!(c_after, "untrusted");
}

/// A TCP listener that accepts every connection and never answers: a server
/// that is up at the transport level and silent at the application level, the
/// worst case for a client, which can only wait for its own timeout. It counts
/// the connections it accepted.
struct Blackhole {
    accepted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Blackhole {
    /// Listen on `address`, retrying briefly while the previous owner of the
    /// port releases it.
    fn bind(address: std::net::SocketAddr) -> Self {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let listener = loop {
            match std::net::TcpListener::bind(address) {
                Ok(listener) => break listener,
                Err(error) if std::time::Instant::now() < deadline => {
                    let _ = error;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => panic!("bind the blackhole on {address}: {error}"),
            }
        };
        listener.set_nonblocking(true).expect("non-blocking blackhole");
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker = std::thread::spawn({
            let accepted = accepted.clone();
            let stop = stop.clone();
            move || {
                // Held, never read or written, until the blackhole is dropped.
                let mut held = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            accepted.fetch_add(1, Ordering::Relaxed);
                            held.push(stream);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            }
        });
        Self {
            accepted,
            stop,
            worker: Some(worker),
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::Relaxed)
    }
}

impl Drop for Blackhole {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Real server, then a blackhole on its address. A server the user named that
/// stops answering — it accepts the connection and never replies — does not
/// stall every `ah` command in an enrolled workspace
/// (`specs/Workspaces.md` §"Where enrollment state lives" → "An unreachable
/// server"):
///
/// - while the server answers, `ah config --explain` resolves a DB workspace
///   value from it, and this machine keeps a copy of the answer;
/// - the first command after the server went silent waits for the read's
///   timeout, then resolves the same value from the kept copy, reported as
///   STALE;
/// - the next command does not contact the server at all (the blackhole
///   accepts no further connection), returns well within the read's timeout,
///   and still resolves the value from the kept copy, reported as STALE;
/// - a machine that kept a copy and then unenrolled the workspace through the
///   server (revoking its own record) does not use that copy.
///
/// Negative control: a machine with no kept copy merges nothing from the
/// silent server; and with the server named only by the checkout's own
/// configuration, neither the server nor the kept copy is used — the value
/// does not resolve and the layer is NOT READ.
///
/// Vacuity guard: the first command after the switch is asserted to have
/// connected to the blackhole and to have waited at least most of the read's
/// three-second timeout, so the silence is real and the second command's
/// speed is the backoff's doing.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_unreachable_server_does_not_stall_every_command() {
    let mut log = FailureLog::new(
        "wa1-catalog",
        "e2e_wa1_unreachable_server_does_not_stall_every_command",
    );
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("stale-org").await;
    let team = server.create_team(&org, "team").await;
    let admin = server.member_with_org_role("admin", &org, &team, "team_admin", "admin").await;
    let remote = server.base_url.clone();
    let address: std::net::SocketAddr = remote
        .trim_start_matches("http://")
        .parse()
        .expect("the server's loopback address");

    let fixture = workspace_with(&[("README.md", "stale\n")]);
    let machine = Machine::new(&fixture.base, "dev");
    machine.ah_ok(
        &fixture.root,
        Some(&admin),
        &[
            "workspace",
            "enroll",
            "--name",
            "stale",
            "--remote-server",
            &remote,
        ],
        &mut log,
    );
    let (uid, _) = declared_identity(&fixture.root).expect("identity");
    server
        .client(&admin)
        .set_extra_defaults(&ah_rest_api_contract::SetExtensionDefaultsRequest {
            scope: ah_rest_api_contract::ExtensionOptionsScope::Workspace,
            workspace_id: Some(uid.clone()),
            repo_id: None,
            add: vec![ah_rest_api_contract::ExtensionsWithEntry {
                name: "wa1-probe-stale".to_string(),
                version: None,
                options: None,
            }],
            remove: Vec::new(),
        })
        .await
        .unwrap_or_else(|error| panic!("set the DB workspace value of {uid}: {error}"));
    let key = "extensions.wa1-probe-stale.enabled";

    // One timed `ah config <key> --explain`: stdout, stderr and how long it took.
    let explain = |machine: &Machine,
                   checkout: &Path,
                   env: &[(&str, &str)],
                   log: &mut FailureLog|
     -> (String, String, Duration) {
        let started = std::time::Instant::now();
        let output = machine.ah_with_env(
            checkout,
            Some(&admin),
            &["config", key, "--explain"],
            env,
            log,
        );
        let elapsed = started.elapsed();
        assert!(
            output.status.success(),
            "ah config {key} --explain: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            elapsed,
        )
    };
    let user_named = [("AH_REMOTE_SERVER", remote.as_str())];
    let (answered, _, _) = explain(&machine, &fixture.root, &user_named, &mut log);

    // A copy of the checkout that names the server itself.
    let named_by_checkout = fixture.base.join("named-by-checkout");
    let copied = Command::new("cp")
        .arg("-a")
        .arg(&fixture.root)
        .arg(&named_by_checkout)
        .status()
        .expect("copy the checkout");
    assert!(copied.success(), "cp -a failed");
    std::fs::create_dir_all(named_by_checkout.join(".agents")).expect(".agents");
    std::fs::write(
        named_by_checkout.join(".agents/config.toml"),
        format!("remote-server = \"{remote}\"\n"),
    )
    .expect("the checkout names the server");

    // A machine that keeps the server's answer, and then unenrolls the
    // workspace through the server, which revokes its own record too. Its
    // kept answer must not outlive that.
    let revoked = Machine::new(&fixture.base, "revoked");
    let (revoked_answered, _, _) = explain(&revoked, &fixture.root, &user_named, &mut log);
    revoked.ah_ok(
        &fixture.root,
        Some(&admin),
        &["workspace", "unenroll", "--remote-server", &remote],
        &mut log,
    );
    let revoked_kept = std::fs::read_dir(revoked.home.join("ah/workspace-db-layer-cache"))
        .map(|entries| entries.count())
        .unwrap_or(0);

    // The server goes silent: it still accepts connections, and never answers.
    server.stop().await;
    let blackhole = Blackhole::bind(address);
    let (first, first_warning, first_elapsed) =
        explain(&machine, &fixture.root, &user_named, &mut log);
    let contacts_after_first = blackhole.accepted();
    let (second, _, second_elapsed) = explain(&machine, &fixture.root, &user_named, &mut log);
    let contacts_after_second = blackhole.accepted();
    let layers = machine.ah_with_env(
        &fixture.root,
        Some(&admin),
        &["config", "--explain"],
        &user_named,
        &mut log,
    );
    let layers = String::from_utf8_lossy(&layers.stdout).into_owned();
    // Negative controls.
    let (named, _, _) = explain(&machine, &named_by_checkout, &[], &mut log);
    let fresh_machine = Machine::new(&fixture.base, "fresh");
    let (uncached, _, _) = explain(&fresh_machine, &fixture.root, &user_named, &mut log);
    let (revoked_after, revoked_warning, _) =
        explain(&revoked, &fixture.root, &user_named, &mut log);
    drop(blackhole);

    let resolved_from_server = |explain: &str| {
        explain.contains("Winning scope: db-workspace")
            && explain.contains(&format!("server {remote}"))
    };
    assert!(
        resolved_from_server(&answered) && !answered.contains("STALE"),
        "while the server answers, the value resolves from it:\n{answered}"
    );

    // Vacuity guard.
    assert!(
        contacts_after_first >= 1,
        "vacuity: the first command after the switch connected to the silent server"
    );
    assert!(
        first_elapsed >= Duration::from_millis(2500),
        "vacuity: the silent server stalls a read until its timeout ({first_elapsed:?})"
    );

    // The first command waited once, and fell back to the kept answer.
    assert!(
        resolved_from_server(&first) && first.contains("STALE"),
        "the kept answer resolves the value, reported as stale:\n{first}"
    );
    assert!(
        first_warning.contains("was not reached") && first_warning.contains("cached copy"),
        "a warning names the failure:\n{first_warning}"
    );
    // The next one does not ask the server at all, and does not wait.
    assert_eq!(
        contacts_after_second, contacts_after_first,
        "within the backoff the silent server is not contacted again"
    );
    // Timing is a corollary of the contact count above, measured relative to
    // the first command (both pay the same process start-up, which a loaded
    // host slows alike): the first waited out the three-second read, the
    // second did not wait at all.
    assert!(
        second_elapsed + Duration::from_millis(1500) < first_elapsed,
        "the second command must not wait for the silent server ({second_elapsed:?}, the \
         first took {first_elapsed:?})"
    );
    assert!(
        resolved_from_server(&second) && second.contains("STALE"),
        "the second command still resolves the value from the kept answer:\n{second}"
    );
    assert!(
        layers.contains("STALE") && layers.contains("loaded from the cache (extensions)"),
        "the layer listing reports the stale layer:\n{layers}"
    );

    // Negative controls.
    assert!(
        named.contains(&format!("Configuration key '{key}' not found")),
        "a server the checkout names is neither asked nor served from the cache:\n{named}"
    );
    assert!(
        uncached.contains(&format!("Configuration key '{key}' not found")),
        "a machine with no kept answer merges nothing from the silent server:\n{uncached}"
    );
    assert!(
        resolved_from_server(&revoked_answered) && revoked_kept >= 1,
        "vacuity: the revoking machine resolved the value from the server and kept the \
         answer ({revoked_kept} cache entries):\n{revoked_answered}"
    );
    assert!(
        revoked_after.contains(&format!("Configuration key '{key}' not found"))
            && revoked_warning.contains("not in force"),
        "a kept answer is not used once this machine's enrollment is revoked:\n\
         {revoked_after}\n{revoked_warning}"
    );
}

/// Store `profiles` as the organization-level `execution-profiles`
/// configuration fragment of `org_id`, as the database owner (the
/// configuration API has no generic fragment write; the server reads the
/// fragment exactly as it reads one written through it).
async fn set_org_execution_profiles(
    server: &HostedServer,
    org_id: &str,
    profiles: serde_json::Value,
) {
    let document = serde_json::json!({ "execution-profiles": profiles });
    sqlx::query(
        "INSERT INTO config_fragments \
           (org_id, scope, scope_key, fragment_name, document, enforced, version, updated_by, \
            updated_at) \
         VALUES ($1, 'org', '', 'execution-profiles', CAST($2 AS jsonb), '[]'::jsonb, 1, \
                 'wa4-test', '2026-10-13T00:00:00Z')",
    )
    .bind(org_id)
    .bind(document.to_string())
    .execute(&server.seed)
    .await
    .unwrap_or_else(|error| panic!("store the execution profiles of {org_id}: {error}"));
}

/// WA4 on the real hosted server: execution profile publication and published
/// revisions are scoped to the caller's organization and team
/// (`specs/Execution-Profiles.md` § "Published revisions and bindings";
/// `specs/REST-Service/API.md` § "Execution Profiles").
///
/// A team member without `ManageTeamResources` cannot publish (403) and stores
/// nothing; a member who holds it publishes. Another team of the same
/// organization and another organization cannot read the revision (404) or
/// preview it (an `unknown-revision` diagnostic, no field of it), although its
/// address is known to them; publishing the identical definition there stores
/// a separate revision (201, not "already published"), so a digest reveals
/// nothing across teams or tenants. The preview reports credential
/// references, never a credential.
///
/// Vacuity guard: the revision row is asserted to exist (as the database
/// owner) before the refusals are checked, so a 404 hides a real row.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa4_hosted_publication_and_revisions_are_team_scoped() {
    use ah_rest_api_contract::{
        DiagnosticCode, ExecutionProfilePreviewRequest, PublishExecutionProfileRequest,
    };

    let _log = FailureLog::new(
        "wa1-catalog",
        "e2e_wa4_hosted_publication_and_revisions_are_team_scoped",
    );
    let server = HostedServer::start(&log_dir()).await;
    let org = server.create_org("profiles-org").await;
    let other_org = server.create_org("profiles-other-org").await;
    let team_a = server.create_team(&org, "team-a").await;
    let team_b = server.create_team(&org, "team-b").await;
    let team_c = server.create_team(&other_org, "team-c").await;
    let alice = server.member("alice", &org, &team_a, "member").await;
    let anna = server.member("anna", &org, &team_a, "viewer").await;
    let bob = server.member("bob", &org, &team_b, "member").await;
    let carol = server.member("carol", &other_org, &team_c, "member").await;
    let profile = serde_json::json!({ "triage": {
        "agent": "claude",
        "model": "sonnet",
        "capabilities": ["issues.read"],
        "credential-refs": ["tracker-bot"],
        "max-runtime": "30m",
    } });
    set_org_execution_profiles(&server, &org, profile.clone()).await;
    set_org_execution_profiles(&server, &other_org, profile).await;
    let rows = |org_id: String| {
        let seed = server.seed.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT team_key || ':' || revision FROM execution_profile_revisions \
                 WHERE org_id = $1 ORDER BY team_key",
            )
            .bind(org_id)
            .fetch_all(&seed)
            .await
            .expect("read the stored revisions")
        }
    };
    let publish = PublishExecutionProfileRequest::default();

    let refused = server
        .client(&anna)
        .publish_execution_profile("triage", &publish)
        .await
        .expect_err("a viewer cannot publish");
    let after_refusal = rows(org.clone()).await;
    let published = server
        .client(&alice)
        .publish_execution_profile("triage", &publish)
        .await
        .expect("a member publishes");
    let stored = rows(org.clone()).await;
    let read_by_viewer = server
        .client(&anna)
        .get_execution_profile_revision(&published.revision)
        .await
        .expect("a member of the owning team reads it");
    let read_by_other_team = server
        .client(&bob)
        .get_execution_profile_revision(&published.revision)
        .await
        .expect_err("another team must not read it");
    let read_by_other_org = server
        .client(&carol)
        .get_execution_profile_revision(&published.revision)
        .await
        .expect_err("another organization must not read it");
    let pinned = |revision: &str| ExecutionProfilePreviewRequest {
        revision: Some(revision.to_string()),
        ..ExecutionProfilePreviewRequest::default()
    };
    let previewed_by_owner = server
        .client(&alice)
        .preview_execution_profile(&pinned(&published.revision))
        .await
        .expect("the owning team previews it");
    let previewed_by_other_org = server
        .client(&carol)
        .preview_execution_profile(&pinned(&published.revision))
        .await
        .expect("a preview of an unknown revision answers with diagnostics");
    let published_by_other_team = server
        .client(&bob)
        .publish_execution_profile("triage", &publish)
        .await
        .expect("another team publishes the same definition");
    let published_by_other_org = server
        .client(&carol)
        .publish_execution_profile("triage", &publish)
        .await
        .expect("another organization publishes the same definition");
    let stored_after = rows(org.clone()).await;
    let other_org_rows = rows(other_org.clone()).await;
    server.stop().await;

    assert_eq!(refusal_status(&refused), 403, "{refused}");
    assert!(
        after_refusal.is_empty(),
        "a refused publication stores nothing: {after_refusal:?}"
    );
    assert!(published.created, "{published:?}");
    assert_eq!(
        stored,
        vec![format!("{team_a}:{}", published.revision)],
        "vacuity: the revision row exists, owned by team A"
    );
    assert_eq!(read_by_viewer.document, published.document);
    assert_eq!(
        refusal_status(&read_by_other_team),
        404,
        "{read_by_other_team}"
    );
    assert_eq!(
        refusal_status(&read_by_other_org),
        404,
        "{read_by_other_org}"
    );
    assert!(
        !read_by_other_org.to_string().contains("tracker-bot"),
        "a refusal leaks nothing of the revision: {read_by_other_org}"
    );

    assert_eq!(
        previewed_by_owner.revision.as_deref(),
        Some(published.revision.as_str())
    );
    assert_eq!(
        previewed_by_owner.fields["max-runtime"],
        serde_json::json!("30m")
    );
    assert_eq!(
        previewed_by_owner.required_connections.credential_refs,
        vec!["tracker-bot".to_string()],
        "the preview names credential references"
    );
    let owner_preview = serde_json::to_string(&previewed_by_owner).expect("serialize");
    assert!(
        !owner_preview.contains("apiKey") && !owner_preview.contains("secret"),
        "the preview carries no credential: {owner_preview}"
    );
    assert!(!previewed_by_other_org.launchable);
    assert!(
        previewed_by_other_org
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::UnknownRevision),
        "{:?}",
        previewed_by_other_org.diagnostics
    );
    assert!(
        previewed_by_other_org.fields.get("max-runtime").is_none()
            && previewed_by_other_org.required_connections.credential_refs.is_empty(),
        "nothing of another organization's revision is previewed: {previewed_by_other_org:?}"
    );

    assert!(
        published_by_other_team.created && published_by_other_org.created,
        "the same definition is a new revision in another team and another organization"
    );
    assert_eq!(published_by_other_team.revision, published.revision);
    assert_eq!(published_by_other_org.revision, published.revision);
    let mut expected = vec![
        format!("{team_a}:{}", published.revision),
        format!("{team_b}:{}", published.revision),
    ];
    expected.sort();
    assert_eq!(stored_after, expected, "one row per team");
    assert_eq!(
        other_org_rows,
        vec![format!("{team_c}:{}", published.revision)]
    );
}

/// Every directory named `snapshots` below `root`, for diagnostics.
fn snapshot_dirs(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if entry.file_name() == "snapshots" {
                    found.push(path.clone());
                }
                stack.push(path);
            }
        }
    }
    found
}

/// Store `definitions` as the `starting-points` fragment of the DB workspace
/// layer of workspace `uid`, as the database owner (the configuration API has
/// no generic fragment write; the server reads the fragment exactly as it
/// reads one written through it).
async fn set_workspace_starting_points(
    server: &HostedServer,
    org_id: &str,
    uid: &str,
    definitions: serde_json::Value,
) {
    let document = serde_json::json!({ "starting-points": definitions });
    sqlx::query(
        "INSERT INTO config_fragments \
           (org_id, scope, scope_key, fragment_name, document, enforced, version, updated_by, \
            updated_at) \
         VALUES ($1, 'workspace', $2, 'starting-points', CAST($3 AS jsonb), '[]'::jsonb, 1, \
                 'nsp1-test', '2026-11-17T00:00:00Z')",
    )
    .bind(org_id)
    .bind(uid)
    .bind(document.to_string())
    .execute(&server.seed)
    .await
    .unwrap_or_else(|error| panic!("store the starting points of {uid}: {error}"));
}

/// NSP1 on the real hosted server and the real `ah`: `ah starting-points`
/// list, show and resolve and the REST endpoints behind them
/// (`GET /api/v1/workspaces/{id}/starting-points[/{name}[/resolution]]`)
/// return the same non-empty definitions and descriptors for an enrolled
/// workspace, scoped by the caller's team
/// (`specs/Named-Starting-Points.md` § "Definition" → "Command line and
/// REST").
///
/// The definitions are the workspace's DB workspace layer. The resolution is
/// planned by the server's built-in plain Git materializer (this build's
/// `ah __project-materializer plain-git`, through `AH_BIN`) from the snapshot
/// `ah workspace materialize` recorded for the enrolled commit in
/// the project materializer directory the server is configured with; the
/// server never fetches.
///
/// Vacuity guard: both lists are asserted to contain the defined starting
/// points, valid, and each resolution a non-empty closure.
///
/// Negative control: a member of another team receives none of them (404 on
/// every endpoint, a failing CLI that prints none of the names).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp1_cli_and_rest_agree() {
    use ah_rest_api_contract::{
        NamedStartingPoint, NamedStartingPointList, NamedStartingPointResolution,
    };

    let mut log = FailureLog::new("wa1-catalog", "e2e_nsp1_cli_and_rest_agree");
    // The in-process server starts its built-in plain Git materializer as
    // `$AH_BIN __project-materializer plain-git`: this build's `ah`.
    // SAFETY: nextest runs each test in its own process; set before the
    // server or any other thread that reads the environment starts.
    unsafe {
        std::env::set_var("AH_BIN", env!("CARGO_BIN_EXE_ah"));
    }
    log.note(&format!("ah under test: {}", env!("CARGO_BIN_EXE_ah")));
    let fixture = WorkspaceFixture::builder()
        .member("app")
        .member("lib")
        .member("tool")
        .project("web", &["app"])
        .project("tools", &["tool"])
        .depends_on("app", "lib")
        .build()
        .expect("fixture");
    fixture.commit_membership(".agents/projects.toml").expect("membership");
    // A committed workspace file, so the enrollment accepts a revision.
    fixture
        .commit_files(
            &fixture.root,
            &[(WORKSPACE_FILE_PATH, "# NSP1 named starting points\n")],
            "workspace file",
        )
        .expect("commit the workspace file");
    let machine = Machine::new(&fixture.base, "dev");
    // `ah`'s project materializer directory on this machine
    // (`ah_core::project_materializer_dir`, under XDG_DATA_HOME), which the
    // server is configured to plan from.
    let materializers = machine.home.join(".local/share/agent-harbor/project-materializers");
    let server = Box::pin(HostedServer::start_with(
        &log_dir(),
        Some(materializers.clone()),
    ))
    .await;
    let org = server.create_org("nsp1-org").await;
    let team_a = server.create_team(&org, "team-a").await;
    let team_b = server.create_team(&org, "team-b").await;
    let admin = server.member("ada", &org, &team_a, "team_admin").await;
    let bob = server.member("bob", &org, &team_b, "member").await;
    let remote = server.base_url.clone();

    machine.ah_ok(
        &fixture.root,
        Some(&admin),
        &[
            "workspace",
            "enroll",
            "--name",
            "nsp1",
            "--remote-server",
            &remote,
        ],
        &mut log,
    );
    let (uid, _) = declared_identity(&fixture.root).expect("identity");
    let enrolled = server.client(&admin).get_workspace(&uid).await.expect("read the workspace");
    let revision = enrolled.enrollment.revision.clone().expect("an enrolled revision");
    let head = fixture.git(&fixture.root, &["rev-parse", "HEAD"]).expect("HEAD");
    assert_eq!(
        revision, head,
        "the enrolled revision is the checkout's HEAD"
    );
    // Record the snapshot of that commit, as a developer's materialization
    // does (a dry run keeps its state in a temporary directory).
    let destination = fixture.base.join("materialized");
    machine.ah_ok(
        &fixture.root,
        Some(&admin),
        &[
            "workspace",
            "materialize",
            "--project",
            "web",
            &destination.display().to_string(),
        ],
        &mut log,
    );
    let recorded =
        ah_project_materializer::snapshots::SnapshotStore::new(&materializers.join("state"))
            .latest_for_commit("plain-git", &revision)
            .expect("read the snapshot store");
    assert!(
        recorded.is_some(),
        "vacuity: a snapshot of the enrolled commit is recorded where the server plans from \
         ({}); snapshot stores under the machine's home: {:?}",
        materializers.display(),
        snapshot_dirs(&machine.home)
    );

    set_workspace_starting_points(
        &server,
        &org,
        &uid,
        serde_json::json!({
            "web": {
                "source": { "workspace": uid, "repositories": ["app"] },
                "recipe": { "commands": [["make", "all"]] },
                "cache": { "mode": "composable" }
            },
            "web-by-name": { "source": { "workspace": uid, "subset": "web" } }
        }),
    )
    .await;
    let names = vec!["web".to_string(), "web-by-name".to_string()];

    // REST, as a member of the owning team.
    let client = server.client(&admin);
    let rest_list = client.list_named_starting_points(&uid).await.expect("REST list");
    let rest_show = client.get_named_starting_point(&uid, "web").await.expect("REST show");
    let mut rest_resolutions = Vec::new();
    for name in &names {
        rest_resolutions.push(
            client
                .resolve_named_starting_point(&uid, name)
                .await
                .unwrap_or_else(|error| panic!("REST resolve {name}: {error}")),
        );
    }

    // The CLI, as the same member.
    let cli_json = |args: &[&str], log: &mut FailureLog| -> serde_json::Value {
        let mut full: Vec<&str> = vec!["starting-points"];
        full.extend_from_slice(args);
        full.extend_from_slice(&["--workspace", &uid, "--remote-server", &remote, "--json"]);
        let stdout = machine.ah_ok(&fixture.root, Some(&admin), &full, log);
        serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("{full:?}: {error}\n{stdout}"))
    };
    let cli_list: NamedStartingPointList =
        serde_json::from_value(cli_json(&["list"], &mut log)).expect("CLI list");
    let cli_show: NamedStartingPoint =
        serde_json::from_value(cli_json(&["show", "web"], &mut log)).expect("CLI show");
    let mut cli_resolutions: Vec<NamedStartingPointResolution> = Vec::new();
    for name in &names {
        cli_resolutions.push(
            serde_json::from_value(cli_json(&["resolve", name], &mut log)).expect("CLI resolve"),
        );
    }

    // Another team: none of it.
    let other = server.client(&bob);
    let other_list = other.list_named_starting_points(&uid).await;
    let other_show = other.get_named_starting_point(&uid, "web").await;
    let other_resolve = other.resolve_named_starting_point(&uid, "web").await;
    let other_cli = machine.ah(
        &fixture.root,
        Some(&bob),
        &[
            "starting-points",
            "list",
            "--workspace",
            &uid,
            "--remote-server",
            &remote,
            "--json",
        ],
        &mut log,
    );
    server.stop().await;

    // Vacuity guard: both lists hold the defined starting points, valid.
    let listed = |list: &NamedStartingPointList| -> Vec<String> {
        list.starting_points.iter().map(|entry| entry.name.clone()).collect()
    };
    assert_eq!(listed(&rest_list), names, "{rest_list:?}");
    assert_eq!(listed(&cli_list), names, "{cli_list:?}");
    assert!(
        rest_list.starting_points.iter().all(|entry| entry.valid),
        "{rest_list:?}"
    );
    assert!(
        rest_list
            .starting_points
            .iter()
            .all(|entry| entry.origin_scope == "db-workspace"),
        "{rest_list:?}"
    );
    // The CLI and REST agree.
    assert_eq!(cli_list, rest_list);
    assert_eq!(cli_show, rest_show);
    assert_eq!(
        rest_show.definition["source"]["repositories"],
        serde_json::json!(["app"])
    );
    assert_eq!(cli_resolutions, rest_resolutions);
    for resolution in &rest_resolutions {
        let closure = resolution.descriptor["inputs"]["closure"].clone();
        assert_eq!(closure, serde_json::json!(["app", "lib"]), "{resolution:?}");
        assert_eq!(
            resolution.descriptor["inputs"]["source"]["commit"],
            revision.as_str()
        );
        assert_eq!(
            resolution.descriptor["inputs"]["source"]["workspace"],
            uid.as_str()
        );
        assert!(resolution.cache_key.starts_with("wsp1-"), "{resolution:?}");
        assert_eq!(
            resolution.descriptor["incidental"],
            serde_json::json!({
                "source_checkout": null,
                "preparer_cache": null,
                "materializer_executable": null
            }),
            "the server's own paths are not answered"
        );
    }
    // The explicit selection and the subset select the same repositories,
    // with different recipes.
    assert_eq!(rest_resolutions[0].selected, rest_resolutions[1].selected);
    assert_ne!(rest_resolutions[0].cache_key, rest_resolutions[1].cache_key);

    // Negative control: another team receives none of them.
    for refused in [
        other_list.map(|_| ()),
        other_show.map(|_| ()),
        other_resolve.map(|_| ()),
    ] {
        let error = refused.expect_err("another team must not read the starting points");
        assert_eq!(refusal_status(&error), 404, "{error}");
    }
    let other_stdout = String::from_utf8_lossy(&other_cli.stdout);
    assert!(!other_cli.status.success(), "another team's CLI list fails");
    assert!(
        !other_stdout.contains("web-by-name") && !other_stdout.contains("\"web\""),
        "another team's CLI prints none of them: {other_stdout}"
    );
}
