// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! M9 verification tests for the enrollment forms of `ah login` and
//! `ah logout --enrollment` (formerly `ah enroll`).
//!
//! Tests:
//! - `ah_enroll_install_writes_toml_entry`
//! - `ah_enroll_uninstall_wipes_identity_materials`
//! - `ah_enroll_list_tags_row_provenance_at_the_cli_boundary`
//! - `test_enroll_share_widens_owner_scoped_executor_to_team` (Fleet Connect M1)

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::tempdir;

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

fn state_subdir(root: &std::path::Path) -> PathBuf {
    root.join("agent-harbor").join("enrollment-daemon")
}

#[test]
fn ah_enroll_install_writes_toml_entry() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = tempdir().expect("tempdir");

    // Initial install.
    let output = Command::new(ah_bin())
        .args([
            "login",
            "--server",
            "https://x.example",
            "--enrollment",
            "x",
            // No token: `--identity-provider spiffe` (the default) is what
            // selects the unattended form, which writes the row regardless.
            "--identity-provider",
            "spiffe",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("the unattended ah login must run");
    assert!(
        output.status.success(),
        "install failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let toml_path = state_subdir(xdg_state.path()).join("enrollments.toml");
    assert!(
        toml_path.exists(),
        "enrollments.toml not created at {}",
        toml_path.display()
    );

    let body = fs::read_to_string(&toml_path).expect("read toml");
    assert!(body.contains("name = \"x\""), "expected name entry: {body}");
    assert!(
        body.contains("remote-server = \"https://x.example\""),
        "expected remote-server entry: {body}"
    );

    // Mode 0640 + owned by calling user (Unix).
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(&toml_path).expect("stat");
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "expected mode 0640, got 0o{:o}", mode);
        // SAFETY: getuid is always safe.
        let my_uid = unsafe { libc::getuid() };
        assert_eq!(meta.uid(), my_uid, "expected owner to be calling uid");
    }

    // Idempotent update: same --name, different URL ⇒ entry replaced
    // (still exactly one entry).
    let output = Command::new(ah_bin())
        .args([
            "login",
            "--server",
            "https://y.example",
            "--enrollment",
            "x",
            // No token: `--identity-provider spiffe` (the default) is what
            // selects the unattended form, which writes the row regardless.
            "--identity-provider",
            "spiffe",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("the unattended ah login (update) must run");
    assert!(output.status.success(), "second install failed");

    let body = fs::read_to_string(&toml_path).expect("read toml");
    let entry_count = body.matches("name = \"x\"").count();
    assert_eq!(entry_count, 1, "duplicate entry detected on update: {body}");
    assert!(
        body.contains("remote-server = \"https://y.example\""),
        "URL was not updated: {body}"
    );
    assert!(
        !body.contains("https://x.example"),
        "old URL leaked into toml: {body}"
    );
}

#[test]
fn ah_enroll_uninstall_wipes_identity_materials() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = tempdir().expect("tempdir");

    // Install two enrollments so we can verify only the targeted one
    // is wiped.
    for (name, url) in [("x", "https://x.example"), ("y", "https://y.example")] {
        let output = Command::new(ah_bin())
            .args([
                "login",
                "--server",
                url,
                "--enrollment",
                name,
                "--identity-provider",
                "spiffe",
            ])
            .env("XDG_STATE_HOME", xdg_state.path())
            .env("XDG_RUNTIME_DIR", xdg_runtime.path())
            .reliable_output()
            .expect("the unattended ah login must run");
        assert!(
            output.status.success(),
            "install '{}' failed: {}",
            name,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let state = state_subdir(xdg_state.path());
    let x_dir = state.join("x");
    let y_dir = state.join("y");
    fs::create_dir_all(&x_dir).expect("mkdir x");
    fs::create_dir_all(&y_dir).expect("mkdir y");
    let x_sentinel = x_dir.join("identity.crt");
    let y_sentinel = y_dir.join("identity.crt");
    fs::write(&x_sentinel, b"-----X-----").expect("write x sentinel");
    fs::write(&y_sentinel, b"-----Y-----").expect("write y sentinel");

    // Uninstall x.
    let output = Command::new(ah_bin())
        .args(["logout", "--enrollment", "x"])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("ah logout --enrollment must run");
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // (1) TOML entry gone.
    let toml_path = state.join("enrollments.toml");
    let body = fs::read_to_string(&toml_path).expect("read toml");
    assert!(
        !body.contains("name = \"x\""),
        "x entry not removed from toml: {body}"
    );
    assert!(
        body.contains("name = \"y\""),
        "y entry was wiped too: {body}"
    );

    // (2) per-enrollment subdir for x fully removed.
    assert!(
        !x_dir.exists(),
        "per-enrollment dir for x still present at {}",
        x_dir.display()
    );

    // (3) other enrollments' subdirs untouched.
    assert!(
        y_sentinel.exists(),
        "y sentinel was wiped at {}",
        y_sentinel.display()
    );
}

/// Fleet Connect M0, higher-layer companion to
/// `enroll::tests::test_enroll_list_renders_source_column`.
///
/// The unit test pins the two renderers; this one proves the rule survives
/// being wired into the real binary, which is what the deliverable actually
/// promises the user. Per
/// `docs/contributors/Designing-Automated-Tests.md` ("then add a higher-layer
/// test that proves the unit's fix shows up at the user-facing boundary"), the
/// three things only this layer can check are:
///
/// 1. The unattended `ah login` really stamps `source = "operator"` into
///    `enrollments.toml` (Executor-Enrollment.md §2.4.4), rather than that
///    merely being true of an in-memory `EnrollmentEntry`.
/// 2. The real registry loader accepts a `source = "auto"` row — the shape the
///    M1/M2 daemon will write — and does not reject the unknown-until-now key.
/// 3. `ah login list` with no daemon listening reaches the on-disk fallback
///    branch and tags both rows there.
///
/// No daemon is started, so the control-socket probe in `run_list` fails and
/// the registry branch is the one under test; `XDG_RUNTIME_DIR` points at an
/// empty temp dir precisely so no socket can be found.
///
/// @tag fleet-connect
/// @spec specs/Executor-Enrollment.md#244-source--auto-rows-are-daemon-owned
#[test]
fn ah_enroll_list_tags_row_provenance_at_the_cli_boundary() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = tempdir().expect("tempdir");

    let output = Command::new(ah_bin())
        .args([
            "login",
            "--server",
            "https://ops.example",
            "--enrollment",
            "ops",
            // No token: `--identity-provider spiffe` (the default) is what
            // selects the unattended form, which writes the row regardless.
            "--identity-provider",
            "spiffe",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("the unattended ah login must run");
    assert!(
        output.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // (1) The operator provenance is on disk, written by the real binary.
    let toml_path = state_subdir(xdg_state.path()).join("enrollments.toml");
    let body = fs::read_to_string(&toml_path).expect("read toml");
    assert!(
        body.contains("source = \"operator\""),
        "the unattended `ah login` must stamp operator provenance on disk: {body}"
    );
    assert!(
        !body.contains("source = \"auto\""),
        "the unattended `ah login` must never write a daemon-owned row: {body}"
    );

    // (2) Append the row shape the daemon will write in M1/M2 and confirm the
    // real loader accepts it.
    fs::write(
        &toml_path,
        format!(
            "{body}\n[[enrollment]]\nname = \"fleet\"\n\
             remote-server = \"https://fleet.example\"\nsource = \"auto\"\n"
        ),
    )
    .expect("append auto row");

    // (3) The user-facing listing distinguishes the two.
    let output = Command::new(ah_bin())
        .args(["login", "list"])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("ah login list must run");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "list failed: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let ops_line = stdout
        .lines()
        .find(|line| line.starts_with("ops "))
        .unwrap_or_else(|| panic!("no `ops` row in `ah login list` output:\n{stdout}"));
    let fleet_line = stdout
        .lines()
        .find(|line| line.starts_with("fleet "))
        .unwrap_or_else(|| panic!("no `fleet` row in `ah login list` output:\n{stdout}"));
    assert!(
        ops_line.contains("source=operator"),
        "the operator row must be tagged at the CLI boundary: {ops_line}"
    );
    assert!(
        fleet_line.contains("source=auto"),
        "the daemon-managed row must be tagged at the CLI boundary: {fleet_line}"
    );
    assert!(
        !ops_line.contains("source=auto"),
        "the operator row must not be reported as daemon-managed: {ops_line}"
    );
    assert!(
        fleet_line.contains("(daemon offline)"),
        "this test must exercise the on-disk fallback branch, not a live daemon: {fleet_line}"
    );
}

// =============================================================================
// Fleet Connect M1: `ah login share --team <id>`
// =============================================================================

/// Fleet Connect M1's `ah login share --team <id>` at the CLI boundary.
///
/// A self-enrolled executor is owner-scoped: placement considers it only for
/// its enrolling user's own sessions until this command widens it to a team
/// (Executor-Enrollment.md §2.4.5). M1 shipped the CLI plumbing with the
/// authorization living server-side, and tested the server side only. This is
/// the missing half, and it is not a mock: the process under test is the real
/// `ah` binary, and what it talks to over real HTTP is the **real**
/// `share_executor` handler backed by a real database. Only the tenant
/// middleware is stood in for, because its job — turning a bearer token into a
/// principal — is exactly the input this test needs to vary, and the stand-in
/// does it the same way the real one does: no recognized token, no principal.
///
/// Three things only this layer can check:
///
/// 1. The command reaches the server correctly: it resolves the executor id
///    from the enrollment's **staged bootstrap payload** (nothing on the
///    command line names it), it POSTs to `/api/v1/executors/{id}/share`, and
///    it authenticates with the platform session belonging to *that* server
///    rather than with whichever session happens to be stored first.
/// 2. Live team membership is verified before the widening takes effect. A
///    `share` into a team the caller does not belong to is refused **and
///    leaves no authorization row** — a CLI that reported success, or a server
///    that wrote the row anyway, would be an authorization hole rather than a
///    cosmetic bug.
/// 3. Membership is re-read on every call: withdrawing the caller's membership
///    turns the same command that just succeeded into a refusal.
///
/// @tag fleet-connect
/// @spec specs/Public/Executor-Enrollment.md#341-named-verbs-and-the-decision-record
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_enroll_share_widens_owner_scoped_executor_to_team() {
    use share_fixture::*;

    let log = ShareLog::create();
    let state = enrollment_state().await;
    let pool = state.db.pool();

    // A real org with a real team Alice belongs to, and a second team she does
    // not. Bob exists so the "wrong platform session" case has somewhere to go.
    insert_org(pool, SHARE_ORG).await;
    insert_user(pool, ALICE).await;
    insert_user(pool, BOB).await;
    insert_team(pool, TEAM_PLATFORM, SHARE_ORG).await;
    insert_team(pool, TEAM_STRANGERS, SHARE_ORG).await;
    insert_team_member(pool, TEAM_PLATFORM, SHARE_ORG, ALICE).await;

    // Alice self-enrolls her laptop through the real handlers, so the owner
    // binding under test is written by production code.
    let (executor_id, bootstrap_token) = self_enroll_alices_laptop(&state).await;

    // Serve the REAL share handler behind a stand-in tenant middleware.
    let recorder: Recorder = Default::default();
    let server = serve_share_endpoint(state.clone(), recorder.clone()).await;

    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = tempdir().expect("tempdir");
    let ah_home = tempdir().expect("tempdir");
    let env = AhEnv {
        xdg_state: xdg_state.path().to_path_buf(),
        xdg_runtime: xdg_runtime.path().to_path_buf(),
        ah_home: ah_home.path().to_path_buf(),
    };

    // `ah login --bootstrap-token` stages the bootstrap payload the share command later
    // reads the executor id out of. Note what is NOT passed: the executor id.
    let installed = env.run_ah(
        &[
            "login",
            "--server",
            &server.url,
            "--enrollment",
            "fleet",
            "--default",
            "--bootstrap-token",
            &bootstrap_token,
        ],
        &log,
    );
    assert!(
        installed.status.success(),
        "the unattended ah login failed; {}",
        log.context()
    );

    // Two platform sessions: the one for this server, and a decoy for another
    // server that maps to a DIFFERENT user. Picking the wrong one would reach
    // the handler as Bob, who does not own Alice's laptop.
    env.write_platform_sessions(&server.url);

    let authorizations = ExecutorTeamAuthorizationStore::new(pool);
    assert!(
        !authorizations
            .is_authorized(&executor_id, SHARE_ORG, TEAM_PLATFORM)
            .await
            .expect("read authorizations"),
        "the executor must start owner-scoped, or this test proves nothing"
    );

    // (a) A team Alice does not belong to: refused, and nothing is widened.
    let refused = env.run_ah(&["login", "share", "--team", TEAM_STRANGERS], &log);
    assert!(
        !refused.status.success(),
        "sharing into a team the caller does not belong to must fail; {}",
        log.context()
    );
    let stderr = String::from_utf8_lossy(&refused.stderr).to_string();
    assert!(
        stderr.contains("403"),
        "the CLI must surface the server's refusal; {}",
        log.context()
    );
    assert!(
        stderr.contains("team_membership_required"),
        "the CLI must surface the server's error body verbatim so the user \
         learns WHY; {}",
        log.context()
    );
    assert!(
        !authorizations
            .is_authorized(&executor_id, SHARE_ORG, TEAM_STRANGERS)
            .await
            .expect("read authorizations"),
        "a refused share must leave no authorization row behind; {}",
        log.context()
    );

    // The refused attempt still reached the real endpoint, addressed correctly.
    let attempted = recorder.last();
    assert_eq!(
        attempted.uri,
        format!("/api/v1/executors/{executor_id}/share"),
        "the command must resolve the executor id from the staged bootstrap \
         payload and address the documented route; {}",
        log.context()
    );
    assert_eq!(
        attempted.authorization.as_deref(),
        Some(format!("Bearer {ALICE_TOKEN}").as_str()),
        "the command must authenticate with the platform session belonging to \
         THIS server; {}",
        log.context()
    );

    // (b) Alice's own team: the widening takes effect. Named explicitly this
    // time, so both enrollment-resolution branches (the registry default above
    // and `--name` here) are exercised.
    let shared = env.run_ah(
        &["login", "share", "--team", TEAM_PLATFORM, "--name", "fleet"],
        &log,
    );
    assert!(
        shared.status.success(),
        "the owner must be able to widen her own enrollment to her own team; {}",
        log.context()
    );
    let stdout = String::from_utf8_lossy(&shared.stdout).to_string();
    assert!(
        stdout.contains("fleet") && stdout.contains(&executor_id) && stdout.contains(TEAM_PLATFORM),
        "the confirmation must name the enrollment, the executor and the team, \
         got {stdout:?}; {}",
        log.context()
    );
    assert!(
        authorizations
            .is_authorized(&executor_id, SHARE_ORG, TEAM_PLATFORM)
            .await
            .expect("read authorizations"),
        "a successful `ah login share` must persist the widening; {}",
        log.context()
    );

    // (c) Membership is read live, per call. Withdrawing it turns the very same
    // command into a refusal.
    sqlx::query("UPDATE team_members SET status = 'removed' WHERE user_id = ? AND team_id = ?")
        .bind(ALICE)
        .bind(TEAM_PLATFORM)
        .execute(pool)
        .await
        .expect("remove alice from the team");
    let after_removal = env.run_ah(&["login", "share", "--team", TEAM_PLATFORM], &log);
    assert!(
        !after_removal.status.success(),
        "membership must be re-verified on every call, not cached from the \
         call that succeeded; {}",
        log.context()
    );
    assert!(
        String::from_utf8_lossy(&after_removal.stderr).contains("team_membership_required"),
        "the refusal after removal must be the membership one; {}",
        log.context()
    );

    // (d) A share whose request carries no recognized platform session never
    // reaches the handler at all, which is what makes (a)-(c) statements about
    // authorization rather than about a server that trusts its callers.
    env.clobber_platform_sessions(&server.url);
    let unauthenticated = env.run_ah(&["login", "share", "--team", TEAM_PLATFORM], &log);
    assert!(
        !unauthenticated.status.success(),
        "a share with an unrecognized session must fail; {}",
        log.context()
    );
    assert!(
        String::from_utf8_lossy(&unauthenticated.stderr).contains("401"),
        "an unrecognized session must be refused before the handler; {}",
        log.context()
    );

    server.shutdown();
}

/// Fixture for [`test_enroll_share_widens_owner_scoped_executor_to_team`].
///
/// Kept in its own module so the wiring — a real `AppState`, the real share
/// route, and a stand-in for the tenant middleware — does not leak into the
/// other tests in this file.
mod share_fixture {
    use ah_process_output::ReliableOutput;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use ah_local_db::TenantContext;
    use ah_local_db::TenantId;
    use ah_rest_server::config::ServerConfig;
    use ah_rest_server::handlers::executor_enrollment::{
        EnrollRequest, MintBootstrapTokenResponse, SelfEnrollRequest, enroll, self_enroll,
        share_executor,
    };
    use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
    use ah_rest_server::mock_dependencies::MockServerDependencies;
    use ah_rest_server::state::AppState;
    use axum::extract::{Request, State};
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::middleware::Next;
    use axum::response::{IntoResponse, Response};
    use axum::{Extension, Json};
    use sqlx::AnyPool;

    pub use ah_local_db::executor_team_authorizations::ExecutorTeamAuthorizationStore;

    /// The organization every row in this fixture belongs to.
    pub const SHARE_ORG: &str = "5f1d4c3b-2a19-4f87-8bcd-0123456789ab";
    pub const ALICE: &str = "user-alice";
    pub const BOB: &str = "user-bob";
    pub const TEAM_PLATFORM: &str = "team-platform";
    pub const TEAM_STRANGERS: &str = "team-strangers";
    /// Bearer tokens the stand-in middleware maps back to principals. They are
    /// opaque strings on purpose: the CLI must carry whichever one belongs to
    /// the server it is talking to, and cannot derive either.
    pub const ALICE_TOKEN: &str = "alice-platform-session-token";
    pub const BOB_TOKEN: &str = "bob-platform-session-token";
    /// A well-formed §2.4.3 device id (32 lowercase hex characters).
    const SHARE_DEVICE: &str = "7c1e3a5b9d2f4068ac13e57902bd4f68";
    const GATEWAY_URL: &str = "https://exec.agent-harbor.test:443";
    /// A second platform session, for a different server and a different user.
    const DECOY_SERVER: &str = "https://other.agent-harbor.test";

    /// One request the endpoint received, as the wire delivered it.
    #[derive(Debug, Clone)]
    pub struct ReceivedRequest {
        pub uri: String,
        pub authorization: Option<String>,
    }

    /// Shared log of everything that arrived at the share endpoint.
    #[derive(Clone, Default)]
    pub struct Recorder(Arc<Mutex<Vec<ReceivedRequest>>>);

    impl Recorder {
        fn push(&self, request: ReceivedRequest) {
            self.0.lock().expect("recorder lock").push(request);
        }

        /// The most recent request, panicking when the CLI never reached the
        /// server — which is itself a failure worth naming.
        pub fn last(&self) -> ReceivedRequest {
            self.0
                .lock()
                .expect("recorder lock")
                .last()
                .cloned()
                .expect("the CLI never reached the share endpoint")
        }
    }

    /// A per-test log file. Per the project's test-writing guidelines the body
    /// is never printed: a failing assertion prints the path and size instead.
    pub struct ShareLog {
        path: PathBuf,
    }

    impl ShareLog {
        pub fn create() -> Self {
            let dir = PathBuf::from("target").join("test-logs").join("ah-cli").join("enroll-share");
            std::fs::create_dir_all(&dir).expect("create test log directory");
            let path = dir.join(format!("enroll-share-{}.log", uuid::Uuid::new_v4()));
            std::fs::write(&path, b"").expect("create test log");
            Self { path }
        }

        fn record(&self, args: &[&str], output: &std::process::Output) {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .expect("open test log");
            let _ = writeln!(
                file,
                "$ ah {}\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
                args.join(" "),
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        pub fn context(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", self.path.display())
        }
    }

    /// The environment the `ah` child process runs in. Every path it can write
    /// to is a temp dir, so the test never touches the developer's own state.
    pub struct AhEnv {
        pub xdg_state: PathBuf,
        pub xdg_runtime: PathBuf,
        pub ah_home: PathBuf,
    }

    impl AhEnv {
        pub fn run_ah(&self, args: &[&str], log: &ShareLog) -> std::process::Output {
            let output = std::process::Command::new(super::ah_bin())
                .args(args)
                .env("XDG_STATE_HOME", &self.xdg_state)
                .env("XDG_RUNTIME_DIR", &self.xdg_runtime)
                .env("AH_HOME", &self.ah_home)
                .reliable_output()
                .expect("run ah");
            log.record(args, &output);
            output
        }

        fn session_path(&self) -> PathBuf {
            self.ah_home.join("credentials").join("vault").join("session.json")
        }

        /// Stage the session store `ah login` would have written: one session
        /// for the server under test, one decoy for a different server whose
        /// token belongs to a different user.
        pub fn write_platform_sessions(&self, server: &str) {
            self.write_sessions(&[(server, ALICE_TOKEN), (DECOY_SERVER, BOB_TOKEN)]);
        }

        /// Replace the session for `server` with a token the server does not
        /// recognize, leaving the decoy in place.
        pub fn clobber_platform_sessions(&self, server: &str) {
            self.write_sessions(&[
                (server, "expired-or-forged-token"),
                (DECOY_SERVER, BOB_TOKEN),
            ]);
        }

        fn write_sessions(&self, sessions: &[(&str, &str)]) {
            let path = self.session_path();
            std::fs::create_dir_all(path.parent().expect("vault dir")).expect("create vault dir");
            let mut map = serde_json::Map::new();
            for (server, token) in sessions {
                map.insert(
                    (*server).to_string(),
                    serde_json::json!({
                        "server": server,
                        "access_token": token,
                        "refresh_token": format!("{token}-refresh"),
                    }),
                );
            }
            let body = serde_json::json!({ "sessions": map });
            std::fs::write(&path, serde_json::to_vec(&body).expect("encode sessions"))
                .expect("write session store");
        }
    }

    /// A server state with executor enrollment enabled, which is what both the
    /// self-enroll mint and the share route need.
    pub async fn enrollment_state() -> AppState {
        let mut config = ServerConfig::default();
        config.platform.byo_executor_enabled = true;
        config.platform.executor_gateway_url = Some(GATEWAY_URL.to_string());
        MockServerDependencies::new(config).await.expect("mock deps").into_state()
    }

    pub async fn insert_org(pool: &AnyPool, id: &str) {
        sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)")
            .bind(id)
            .bind("share test org")
            .bind(id)
            .execute(pool)
            .await
            .expect("insert org");
    }

    pub async fn insert_user(pool: &AnyPool, id: &str) {
        sqlx::query("INSERT INTO users (id, email) VALUES (?, ?)")
            .bind(id)
            .bind(format!("{id}@example.test"))
            .execute(pool)
            .await
            .expect("insert user");
    }

    pub async fn insert_team(pool: &AnyPool, id: &str, org_id: &str) {
        sqlx::query("INSERT INTO teams (id, org_id, name, slug) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind(org_id)
            .bind(id)
            .bind(id)
            .execute(pool)
            .await
            .expect("insert team");
    }

    pub async fn insert_team_member(pool: &AnyPool, team_id: &str, org_id: &str, user_id: &str) {
        sqlx::query(
            "INSERT INTO team_members (id, team_id, org_id, user_id, role, status)
             VALUES (?, ?, ?, ?, 'member', 'active')",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(team_id)
        .bind(org_id)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("insert team member");
    }

    fn tenant() -> TenantContext {
        TenantContext::new(TenantId::new(SHARE_ORG).expect("valid org uuid"))
    }

    fn alice() -> AuthenticatedTenantPrincipal {
        AuthenticatedTenantPrincipal {
            user_id: Some(ALICE.to_string()),
            role: Some("viewer".to_string()),
        }
    }

    /// Mint and redeem a self-enrollment for Alice's laptop through the real
    /// handlers, returning `(executor_id, bootstrap_token)`. The token is
    /// returned so `ah login --bootstrap-token` can stage it exactly as the daemon
    /// would; redemption is what writes the owner binding the share path
    /// authorizes against.
    pub async fn self_enroll_alices_laptop(state: &AppState) -> (String, String) {
        let minted = self_enroll(
            Extension(tenant()),
            Extension(alice()),
            State(state.clone()),
            HeaderMap::new(),
            Json(SelfEnrollRequest {
                device_id: SHARE_DEVICE.to_string(),
                device_name: Some("alice-mbp".to_string()),
                platform: None,
            }),
        )
        .await;
        assert_eq!(minted.status(), StatusCode::OK, "self-enroll mint");
        let minted: MintBootstrapTokenResponse = decode(minted).await;

        let redeemed = enroll(
            State(state.clone()),
            Json(EnrollRequest {
                method: "jwt_token".to_string(),
                proof: serde_json::json!({ "token": minted.bootstrap_token }),
                vm_id_hint: Some(minted.executor_id.clone()),
            }),
        )
        .await;
        assert_eq!(redeemed.status(), StatusCode::OK, "redeem the capability");

        (minted.executor_id, minted.bootstrap_token)
    }

    async fn decode<T: serde::de::DeserializeOwned>(response: Response) -> T {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("decode body {}: {e}", String::from_utf8_lossy(&bytes)))
    }

    /// Stand in for the tenant middleware: resolve the principal from the
    /// bearer token, exactly as the real one does, and refuse the request
    /// before the handler when there is no recognized session.
    async fn authenticate_and_record(
        State(recorder): State<Recorder>,
        mut req: Request,
        next: Next,
    ) -> Response {
        let authorization = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        recorder.push(ReceivedRequest {
            uri: req.uri().to_string(),
            authorization: authorization.clone(),
        });

        let user_id = match authorization.as_deref().and_then(|v| v.strip_prefix("Bearer ")) {
            Some(ALICE_TOKEN) => ALICE,
            Some(BOB_TOKEN) => BOB,
            _ => {
                return (
                    StatusCode::UNAUTHORIZED,
                    "no recognized platform session for this server",
                )
                    .into_response();
            }
        };
        req.extensions_mut().insert(tenant());
        req.extensions_mut().insert(AuthenticatedTenantPrincipal {
            user_id: Some(user_id.to_string()),
            role: Some("viewer".to_string()),
        });
        next.run(req).await
    }

    /// A live HTTP server hosting the REAL share route.
    pub struct ShareServer {
        pub url: String,
        handle: tokio::task::JoinHandle<()>,
    }

    impl ShareServer {
        pub fn shutdown(self) {
            self.handle.abort();
        }
    }

    pub async fn serve_share_endpoint(state: AppState, recorder: Recorder) -> ShareServer {
        let app = axum::Router::new()
            .route(
                "/api/v1/executors/:id/share",
                axum::routing::post(share_executor),
            )
            .layer(axum::middleware::from_fn_with_state(
                recorder,
                authenticate_and_record,
            ))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        ShareServer {
            url: format!("http://{addr}"),
            handle,
        }
    }
}
