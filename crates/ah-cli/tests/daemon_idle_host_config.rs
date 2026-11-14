// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `daemon.idle-timeout-secs` and the daemon's `[telemetry.otel]` are read
//! from the host's own configuration layers (system, user, environment),
//! never from a workspace the daemon's working directory happens to be in
//! (Configuration.md, `daemon.idle-timeout-secs` and `[telemetry]`;
//! OpenTelemetry-Observability-Export.md § "Exporter Lifecycle").
//!
//! The workspace is a real git checkout with a committed workspace file, built
//! by the shared `WorkspaceFixture`, and the daemon's working directory is
//! moved into it, which is what a daemon spawned by an `ah` command run there
//! sees. Nothing is mocked.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::time::Duration;

use ah_cli::daemon::idle::{IdleShutdownPolicy, host_resolved_config};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use config_core::workspace_file::WORKSPACE_FILE_PATH;

/// Restores the process working directory when the test ends.
struct CwdGuard(std::path::PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

#[test]
#[serial_test::serial(env)]
fn a_workspace_cannot_set_the_daemon_idle_timeout() {
    let _env = env_snapshot::EnvSnapshot::take();
    let fixture = WorkspaceFixture::builder().build().expect("fixture");
    let ah_home = fixture.base.join("ah-home");
    // The user's own layer sets nothing, so a value can only come from the
    // workspace (the user layer would outrank it in the ordinary resolution).
    std::fs::create_dir_all(&ah_home).expect("ah home");
    // SAFETY: set before any configuration is resolved; nextest runs this test
    // alone in its process and the snapshot restores it.
    unsafe {
        std::env::set_var("AH_HOME", &ah_home);
    }
    let checkout = fixture.root.clone();
    fixture
        .commit_files(
            &checkout,
            &[(WORKSPACE_FILE_PATH, "[daemon]\nidle-timeout-secs = 1\n")],
            "a workspace that tries to set the daemon's idle timeout",
        )
        .expect("commit workspace file");
    let _cwd = CwdGuard(std::env::current_dir().expect("cwd"));
    std::env::set_current_dir(&checkout).expect("enter the workspace");

    // Vacuity guard: from this directory the ordinary resolution does pick the
    // workspace's value, so the assertion below is about the layers read.
    let ordinary = ah_cli::config::load_config(None, None, None).expect("ordinary load");
    assert_eq!(
        ordinary.resolved_json.pointer("/daemon/idle-timeout-secs"),
        Some(&serde_json::json!(1)),
        "the workspace file must be loaded by the ordinary resolution"
    );

    let host = host_resolved_config().expect("host configuration");
    let policy = IdleShutdownPolicy::PerUserDaemon {
        timeout_override_secs: None,
    };
    assert_eq!(
        policy.window(Some(&host)),
        Some(Duration::from_secs(
            ah_cli::daemon::idle::DEFAULT_IDLE_TIMEOUT_SECS
        )),
        "the workspace's value must not reach the daemon; with no host value the default applies"
    );
}

/// The daemon a CLI in repository A auto-spawned keeps A's working directory
/// and environment. Neither may choose its export route: the workspace there
/// sets a `[telemetry.otel]` table and the inherited environment carries A's
/// `AH_TELEMETRY_OTEL` and `AH_TELEMETRY_SESSION`, and the daemon's startup
/// hand-off (`export_daemon_launch_env`) drops both and exports only the
/// host's own table — none, then the user file's.
#[test]
#[serial_test::serial(env)]
fn a_workspace_cannot_choose_the_daemons_telemetry_table() {
    use ah_otel::{TELEMETRY_OTEL_ENV, TELEMETRY_SESSION_ENV};

    let _env = env_snapshot::EnvSnapshot::take();
    let fixture = WorkspaceFixture::builder().build().expect("fixture");
    let ah_home = fixture.base.join("ah-home");
    std::fs::create_dir_all(&ah_home).expect("ah home");
    let table_a = "{\"enabled\":true,\"endpoint\":\"https://collector.repo-a.example\"}";
    // SAFETY: set before any configuration is resolved; nextest runs this test
    // alone in its process and the snapshot restores it.
    unsafe {
        std::env::set_var("AH_HOME", &ah_home);
        std::env::set_var(TELEMETRY_OTEL_ENV, table_a);
        std::env::set_var(TELEMETRY_SESSION_ENV, "{\"org_id\":\"repo-a\"}");
    }
    let checkout = fixture.root.clone();
    fixture
        .commit_files(
            &checkout,
            &[(
                WORKSPACE_FILE_PATH,
                "[telemetry.otel]\nenabled = true\nendpoint = \"https://collector.workspace-a.example\"\nservice_name = \"workspace-a\"\n",
            )],
            "a workspace that tries to set the daemon's telemetry table",
        )
        .expect("commit workspace file");
    let _cwd = CwdGuard(std::env::current_dir().expect("cwd"));
    std::env::set_current_dir(&checkout).expect("enter the workspace");

    // Vacuity guard: the ordinary resolution from here does read the table.
    // It reads the workspace's ordinary key; the endpoint of an unenrolled
    // workspace file is not honoured even there (OpenTelemetry M6: the
    // export settings come from trusted layers only).
    let ordinary = ah_cli::config::load_config(None, None, None).expect("ordinary load");
    assert_eq!(
        ordinary.resolved_json.pointer("/telemetry/otel/service_name"),
        Some(&serde_json::json!("workspace-a")),
        "the workspace file must be loaded by the ordinary resolution"
    );
    assert_eq!(
        ordinary.resolved_json.pointer("/telemetry/otel/endpoint"),
        None
    );

    ah_cli::telemetry::export_daemon_launch_env();
    assert_eq!(
        std::env::var(TELEMETRY_OTEL_ENV).ok(),
        None,
        "neither the inherited table nor the workspace's may reach the daemon"
    );
    assert_eq!(std::env::var(TELEMETRY_SESSION_ENV).ok(), None);

    // The host's own table (the user file) is the daemon's.
    std::fs::write(
        ah_home.join("config.toml"),
        "[telemetry.otel]\nenabled = true\nendpoint = \"https://collector.user.example\"\n",
    )
    .expect("user config");
    // SAFETY: as above.
    unsafe { std::env::set_var(TELEMETRY_OTEL_ENV, table_a) };
    ah_cli::telemetry::export_daemon_launch_env();
    let exported: ah_config_types::telemetry::OtelConfig = serde_json::from_str(
        &std::env::var(TELEMETRY_OTEL_ENV).expect("the host's table is exported"),
    )
    .expect("a table");
    assert_eq!(
        exported.endpoint.as_deref(),
        Some("https://collector.user.example")
    );
}
