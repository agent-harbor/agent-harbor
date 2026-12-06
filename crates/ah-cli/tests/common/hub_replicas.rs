// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hub of several `ah server start` replicas on one real PostgreSQL
//! database — the two-process harness of `specs/Durable-Execution-State-and-HA.md`
//! § 10 (FHA-AREQ1) that the hub HA milestones FHA-M8, FHA-M9, FHA-M10 and
//! FHA-M13 of `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`
//! share.
//!
//! Nothing is mocked. Each replica is the real binary in single-owner
//! PostgreSQL mode (`AH_HUB_POSTGRES_URL`) with `AH_COORDINATION_MODE=db-claimed`
//! and a node id of its own, so the processes coordinate only through the
//! database, as replicas on two hosts do. The database is a fresh one owned
//! by an ordinary role in the cluster `scripts/with-ephemeral-postgres.sh`
//! provides through `DATABASE_URL`; a run without it fails rather than passing
//! vacuously.
//!
//! What the harness gives a test:
//!
//! - [`HubCluster::start`]: start a replica by node id. Each has a home, state
//!   and socket directory of its own, the way each replica host has its own
//!   disk; only the database is shared.
//! - [`Replica::stop`] (SIGTERM, then wait), [`Replica::kill`] (SIGKILL: a
//!   crash or power loss, no shutdown path runs) and [`HubCluster::restart`]
//!   (the same node id and directories again).
//! - [`Replica::tracing_log`]: what one incarnation of the replica logged.
//! - [`HubCluster::pool`]: the database, for assertions on rows.
//!
//! The users of this module include `fleet_connect_harness` beside it
//! (`#[path = "common/fleet_connect_harness.rs"] mod fleet_connect_harness;`),
//! whose process helpers it reuses.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::fleet_connect_harness::{
    ChildGuard, TestLog, ah_bin, wait_for_health, wait_for_pid_file,
};

/// How long a replica may take to publish its endpoints and answer health.
const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// The cluster superuser's URL: `scripts/with-ephemeral-postgres.sh`.
fn admin_url() -> Result<String> {
    std::env::var("DATABASE_URL").context(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

async fn connect(url: &str) -> Result<sqlx::AnyPool> {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(20))
        .connect(url)
        .await
        .with_context(|| format!("connect to {url}"))
}

/// A database owned by a fresh ordinary (non-superuser) role of the same name,
/// dropped with [`HubCluster::shutdown`].
struct ClusterDatabase {
    name: String,
    url: String,
}

impl ClusterDatabase {
    async fn create() -> Result<Self> {
        let admin_url = admin_url()?;
        let name = format!("hubha_{}", uuid::Uuid::new_v4().simple());
        let admin = connect(&admin_url).await?;
        sqlx::query(&format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"))
            .execute(&admin)
            .await?;
        sqlx::query(&format!("CREATE DATABASE {name} OWNER {name}"))
            .execute(&admin)
            .await?;
        admin.close().await;
        // `postgres://postgres@127.0.0.1:<port>/<db>` -> as the owner role.
        let authority = admin_url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(authority, _)| authority.to_string())
            .context("DATABASE_URL has the shape postgres://user@host:port/db")?;
        Ok(Self {
            url: format!("postgres://{name}@{authority}/{name}"),
            name,
        })
    }

    async fn drop_it(&self) {
        if let Ok(admin) = connect(&admin_url().unwrap_or_default()).await {
            let _ = sqlx::query(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ))
            .execute(&admin)
            .await;
            let _ =
                sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name)).execute(&admin).await;
        }
    }
}

/// The replicas of one hub and the database they share.
pub struct HubCluster {
    root: PathBuf,
    database: ClusterDatabase,
    deployment_id: String,
    node_lease_ttl: Duration,
    /// Where each test-log file of a replica's incarnation goes.
    log_dir: PathBuf,
    /// Further environment of every replica ([`Self::with_env`]).
    extra_env: Vec<(String, std::ffi::OsString)>,
    /// The deployment's internal CA the replicas' mutual TLS chains to
    /// (FHA-M9 G2): generated for this cluster, so every forward between
    /// replicas runs over real TLS with real certificates, never a bypass.
    internal_ca: InternalCa,
}

/// A cluster's internal CA ([`HubCluster`]), and the PEM file every replica
/// trusts.
struct InternalCa {
    cert: rcgen::Certificate,
    key: rcgen::KeyPair,
    pem: PathBuf,
}

impl InternalCa {
    fn create(dir: &Path) -> Result<Self> {
        let mut params = rcgen::CertificateParams::default();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "hub replicas test internal CA");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        let key = rcgen::KeyPair::generate().context("internal CA key")?;
        let cert = params.self_signed(&key).context("self-sign the internal CA")?;
        std::fs::create_dir_all(dir).context("create the internal CA dir")?;
        let pem = dir.join("internal-ca.crt");
        std::fs::write(&pem, cert.pem()).context("write the internal CA")?;
        Ok(Self { cert, key, pem })
    }

    /// A certificate for one replica's internal listener, valid for loopback,
    /// for serving and for forwarding (server and client auth); returns its
    /// certificate and key files.
    fn issue(&self, node_id: &str, dir: &Path) -> Result<(PathBuf, PathBuf)> {
        let mut params =
            rcgen::CertificateParams::new(vec!["localhost".to_string()]).context("leaf params")?;
        params.distinguished_name.push(rcgen::DnType::CommonName, node_id);
        params.subject_alt_names.push(rcgen::SanType::IpAddress(std::net::IpAddr::from([
            127, 0, 0, 1,
        ])));
        params.extended_key_usages = vec![
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let key = rcgen::KeyPair::generate().context("leaf key")?;
        let cert = params.signed_by(&key, &self.cert, &self.key).context("sign the leaf")?;
        std::fs::create_dir_all(dir).context("create the replica's TLS dir")?;
        let (cert_path, key_path) = (dir.join("internal.crt"), dir.join("internal.key"));
        std::fs::write(&cert_path, cert.pem()).context("write the leaf")?;
        std::fs::write(&key_path, key.serialize_pem()).context("write the leaf key")?;
        Ok((cert_path, key_path))
    }
}

impl HubCluster {
    /// A client for a replica's internal listener presenting a certificate of
    /// this cluster's internal CA (`trusted`) or of a CA no replica trusts,
    /// and trusting the cluster's CA for the listener's own certificate.
    /// Certificates are made here, in the harness, never by the product.
    /// The cluster's internal CA certificate (PEM).
    pub fn internal_ca_pem(&self) -> &Path {
        &self.internal_ca.pem
    }

    pub fn internal_client(&self, trusted: bool, dir: &Path) -> Result<reqwest::Client> {
        let foreign;
        let ca = if trusted {
            &self.internal_ca
        } else {
            foreign = InternalCa::create(&dir.join("foreign-ca"))?;
            &foreign
        };
        let (cert, key) = ca.issue(
            "test-client",
            &dir.join(if trusted { "trusted" } else { "foreign" }),
        )?;
        let identity = [std::fs::read(cert)?, std::fs::read(key)?].concat();
        Ok(reqwest::Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(
                &self.internal_ca.pem,
            )?)?)
            .identity(reqwest::Identity::from_pem(&identity)?)
            .build()?)
    }
}

/// A loopback port nothing listens on now. The replica binds it a moment
/// later; another process taking it in between makes the start fail loudly.
fn free_loopback_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).context("probe a free port")?;
    Ok(listener.local_addr()?.port())
}

/// One running incarnation of a replica.
pub struct Replica {
    pub node_id: String,
    pub rest_base: String,
    /// The replica's internal endpoint (FHA-M9 G2); `None` on a single node.
    pub internal_url: Option<String>,
    server: ChildGuard,
    tracing_log: PathBuf,
}

impl HubCluster {
    /// A new hub on a fresh database. `node_lease_ttl` is every replica's
    /// `AH_NODE_LEASE_TTL_SECS`: how long a dead replica's sessions and jobs
    /// wait before a peer takes them.
    pub async fn create(root: &Path, log: &TestLog, node_lease_ttl: Duration) -> Result<Self> {
        let database = ClusterDatabase::create().await?;
        Ok(Self {
            root: root.to_path_buf(),
            deployment_id: format!("hub-ha-{}", &database.name[6..14]),
            database,
            node_lease_ttl,
            log_dir: log.path.parent().map(Path::to_path_buf).unwrap_or_default(),
            extra_env: Vec::new(),
            internal_ca: InternalCa::create(&root.join("internal-ca"))?,
        })
    }

    /// Give every replica started from now on this further environment, for
    /// example a stand-in agent (`AH_CLAUDE_BINARY`).
    pub fn with_env(mut self, name: &str, value: impl Into<std::ffi::OsString>) -> Self {
        self.extra_env.push((name.to_string(), value.into()));
        self
    }

    pub fn node_lease_ttl(&self) -> Duration {
        self.node_lease_ttl
    }

    /// The shared database's URL, for running an `ah` command against it.
    pub fn database_url(&self) -> &str {
        &self.database.url
    }

    /// A connection to the shared database, for assertions.
    pub async fn pool(&self) -> Result<sqlx::AnyPool> {
        connect(&self.database.url).await
    }

    fn replica_dir(&self, node_id: &str) -> PathBuf {
        self.root.join(format!("replica-{node_id}"))
    }

    /// Start (or start again) the replica `node_id`. A second start of the
    /// same node id reuses its directories, as a restarted host does.
    pub async fn start(&self, node_id: &str, log: &mut TestLog) -> Result<Replica> {
        self.spawn(node_id, true, log)?.ready(log).await
    }

    /// Start `name` as a **single-node** hub on the same database (no
    /// `AH_COORDINATION_MODE`, node id or deployment id): the hub a
    /// deployment ran before it cut over to replicas.
    pub async fn start_single_node(&self, name: &str, log: &mut TestLog) -> Result<Replica> {
        self.spawn(name, false, log)?.ready(log).await
    }

    /// Start the replicas `node_ids` together: every process is spawned
    /// before any is awaited, so their startup passes race as replicas
    /// started at once on a real deployment do.
    pub async fn start_together(
        &self,
        node_ids: &[&str],
        log: &mut TestLog,
    ) -> Result<Vec<Replica>> {
        let pending: Vec<PendingReplica> = node_ids
            .iter()
            .map(|node_id| self.spawn(node_id, true, log))
            .collect::<Result<_>>()?;
        let mut replicas = Vec::new();
        for replica in pending {
            replicas.push(replica.ready(log).await?);
        }
        Ok(replicas)
    }

    /// Spawn `node_id`'s process, a db-claimed replica when `replica`, and
    /// return before it is ready ([`PendingReplica::ready`]).
    fn spawn(&self, node_id: &str, replica: bool, log: &mut TestLog) -> Result<PendingReplica> {
        let dir = self.replica_dir(node_id);
        let home = dir.join("home");
        let state = dir.join("state");
        let socket_dir = home.join("sockets");
        let pid_file = home.join("server.pid");
        let _ = std::fs::remove_file(&pid_file);
        std::fs::create_dir_all(&socket_dir).context("create the replica's socket dir")?;
        std::fs::create_dir_all(&state).context("create the replica's state dir")?;
        let incarnation = uuid::Uuid::new_v4().simple().to_string();
        let stem = log.path.file_stem().and_then(|s| s.to_str()).unwrap_or("hub").to_string();
        let tracing_log = self.log_dir.join(format!("{stem}.{node_id}.{incarnation}.tracing.log"));
        let stdio_log = self.log_dir.join(format!("{stem}.{node_id}.{incarnation}.stdio.log"));
        let stdio = std::fs::File::create(&stdio_log).context("create the replica's stdio log")?;

        let mut cmd = Command::new(ah_bin());
        cmd.arg("--log-file")
            .arg(&tracing_log)
            .arg("--log-level")
            .arg("info")
            .args(["server", "start", "--rest-port", "0"])
            // The per-host SQLite path the daemon is also given; in PostgreSQL
            // mode the hub's own state is not in it.
            .arg("--db-path")
            .arg(home.join("server.sqlite"))
            .args([
                "--acp-standard-agents=false",
                "--acp-agent-cmd",
                "/bin/echo",
            ])
            .arg("--acp-uds")
            .arg(dir.join("acp.sock"))
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("XDG_STATE_HOME", &state)
            .env("AH_DAEMON_PID_FILE", &pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", dir.join("control.sock"))
            .env("AH_DAEMON_DB_PATH", home.join("server.sqlite"))
            .env("AH_SOCKET_DIR", &socket_dir)
            .env("AH_PREWARM_ENABLED", "false")
            .env("AH_HUB_POSTGRES_URL", &self.database.url)
            .env(
                "AH_NODE_LEASE_TTL_SECS",
                self.node_lease_ttl.as_secs().to_string(),
            )
            // An ambient RUST_LOG would override --log-level and empty the
            // tracing log the assertions read.
            .env_remove("RUST_LOG")
            .env_remove("DATABASE_URL")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_JWT_SECRET")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .envs(self.extra_env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdio.try_clone()?))
            .stderr(Stdio::from(stdio));
        let mut internal_url = None;
        if replica {
            // FHA-M9 (G2): each replica's internal endpoint, with a certificate
            // of the cluster's internal CA.
            let (cert, key) = self.internal_ca.issue(node_id, &dir.join("internal-tls"))?;
            let port = free_loopback_port()?;
            internal_url = Some(format!("https://127.0.0.1:{port}"));
            cmd.env("AH_COORDINATION_MODE", "db-claimed")
                .env("AH_NODE_ID", node_id)
                .env("AH_DEPLOYMENT_ID", &self.deployment_id)
                .env("AH_INTERNAL_LISTEN", format!("127.0.0.1:{port}"))
                .env("AH_INTERNAL_URL", format!("https://127.0.0.1:{port}"))
                .env("AH_INTERNAL_TLS_CERT", cert)
                .env("AH_INTERNAL_TLS_KEY", key)
                .env("AH_INTERNAL_TLS_CA", &self.internal_ca.pem);
        } else {
            cmd.env_remove("AH_COORDINATION_MODE")
                .env_remove("AH_NODE_ID")
                .env_remove("AH_DEPLOYMENT_ID");
            for name in [
                "AH_INTERNAL_LISTEN",
                "AH_INTERNAL_URL",
                "AH_INTERNAL_TLS_CERT",
                "AH_INTERNAL_TLS_KEY",
                "AH_INTERNAL_TLS_CA",
            ] {
                cmd.env_remove(name);
            }
        }
        let server =
            ChildGuard(Some(cmd.spawn().with_context(|| {
                format!("spawn replica {node_id}; {}", log.context())
            })?));
        log.record(format!(
            "replica {node_id} started: tracing={} stdio={}",
            tracing_log.display(),
            stdio_log.display()
        ));
        Ok(PendingReplica {
            node_id: node_id.to_string(),
            internal_url,
            server,
            pid_file,
            tracing_log,
            stdio_log,
        })
    }

    /// Stop `replica` gracefully and start the same node again.
    pub async fn restart(&self, replica: &mut Replica, log: &mut TestLog) -> Result<()> {
        replica.stop(log)?;
        *replica = self.start(&replica.node_id.clone(), log).await?;
        Ok(())
    }

    /// Drop the database. Every replica must be stopped first.
    pub async fn shutdown(self) {
        self.database.drop_it().await;
    }
}

/// A replica whose process runs but is not yet known to be ready.
pub struct PendingReplica {
    node_id: String,
    internal_url: Option<String>,
    server: ChildGuard,
    pid_file: PathBuf,
    tracing_log: PathBuf,
    stdio_log: PathBuf,
}

impl PendingReplica {
    /// Wait until the replica publishes its REST endpoint and answers health.
    pub async fn ready(self, log: &mut TestLog) -> Result<Replica> {
        let Self {
            node_id,
            internal_url,
            server,
            pid_file,
            tracing_log,
            stdio_log,
        } = self;
        let pid = wait_for_pid_file(&pid_file, READY_TIMEOUT, false).await.with_context(|| {
            format!(
                "replica {node_id} never published its REST endpoint; stdio={}; {}",
                std::fs::read_to_string(&stdio_log).unwrap_or_default(),
                log.context()
            )
        })?;
        let rest = pid.rest.context("the PID file carries a REST endpoint")?;
        let rest_base = format!("http://{}:{}", rest.host, rest.port);
        wait_for_health(&rest_base, READY_TIMEOUT)
            .await
            .with_context(|| format!("replica {node_id} healthy; {}", log.context()))?;
        log.record(format!("replica {node_id} healthy at {rest_base}"));
        Ok(Replica {
            node_id: node_id.to_string(),
            rest_base,
            internal_url,
            server,
            tracing_log,
        })
    }
}

impl Replica {
    fn signal(&mut self, signal: nix::sys::signal::Signal) -> Result<Option<std::process::Child>> {
        let Some(child) = self.server.take() else {
            return Ok(None);
        };
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).context("pid range")?);
        nix::sys::signal::kill(pid, signal).with_context(|| format!("send {signal} to {pid}"))?;
        Ok(Some(child))
    }

    /// Stop gracefully: SIGTERM, then wait for the process to exit.
    pub fn stop(&mut self, log: &mut TestLog) -> Result<()> {
        if let Some(mut child) = self.signal(nix::sys::signal::Signal::SIGTERM)? {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if child.try_wait()?.is_some() {
                    break;
                }
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("replica {} ignored SIGTERM for 60 s", self.node_id);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        log.record(format!("replica {} stopped", self.node_id));
        Ok(())
    }

    /// Kill without a shutdown path (SIGKILL), as a crash or power loss does.
    pub fn kill(&mut self, log: &mut TestLog) -> Result<()> {
        if let Some(mut child) = self.signal(nix::sys::signal::Signal::SIGKILL)? {
            child.wait()?;
        }
        log.record(format!("replica {} killed", self.node_id));
        Ok(())
    }

    /// What this incarnation logged.
    pub fn tracing_log(&self) -> String {
        std::fs::read_to_string(&self.tracing_log).unwrap_or_default()
    }

    /// `GET <path>` on this replica, as JSON.
    pub async fn get_json(&self, path: &str) -> Result<serde_json::Value> {
        let response = reqwest::get(format!("{}{path}", self.rest_base))
            .await
            .with_context(|| format!("GET {path} on replica {}", self.node_id))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        ensure!(
            status.is_success(),
            "GET {path} on replica {}: {status} {body}",
            self.node_id
        );
        Ok(serde_json::from_str(&body)?)
    }

    /// `POST <path>` with a JSON body on this replica, as JSON.
    pub async fn post_json(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let response = reqwest::Client::new()
            .post(format!("{}{path}", self.rest_base))
            .json(body)
            .send()
            .await
            .with_context(|| format!("POST {path} on replica {}", self.node_id))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        ensure!(
            status.is_success(),
            "POST {path} on replica {}: {status} {text}",
            self.node_id
        );
        Ok(serde_json::from_str(&text)?)
    }
}

/// Poll `predicate` every 100 ms until it holds or `timeout` passes.
pub async fn eventually<F, Fut>(timeout: Duration, mut predicate: F) -> Result<bool>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if predicate().await? {
            return Ok(true);
        }
        if Instant::now() > deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
