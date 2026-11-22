// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-2: an executor reads where its sessions run
//! (`enrollment.session-runtime`, `[enrollment.guest]`) and which directories
//! it serves session workspaces from (`enrollment.workspace-roots`) from the
//! host's own configuration layers only (system, user, environment), never
//! from a workspace file in the directory the daemon was started in
//! (`specs/Configuration.md`, `enrollment.session-runtime` and
//! `enrollment.workspace-roots`; `specs/Executor-Enrollment.md` §3.1.1).
//!
//! The review of K2c-1 found that both keys were read through the ordinary
//! resolution, which merges the workspace file of the working directory: a
//! repository could have switched a daemon started inside it to guest mode
//! (or back to host mode) and widened the directories it serves.
//!
//! The workspace is a real git checkout with a committed workspace file, built
//! by the shared `WorkspaceFixture`, and the process's working directory is
//! moved into it. Nothing is mocked.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;
#[path = "common/failure_log.rs"]
mod failure_log;

use ah_cli::server::guest_sessions::config::{
    GuestRuntimeConfig, SESSION_RUNTIME_ENV, SessionRuntime, read_host,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use config_core::workspace_file::WORKSPACE_FILE_PATH;
use failure_log::FailureLog;

/// Restores the process working directory when the test ends.
struct CwdGuard(std::path::PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

#[test]
#[serial_test::serial(env)]
fn a_workspace_cannot_choose_the_session_runtime_or_the_served_directories() {
    let mut log = FailureLog::new("guest-sessions", "host-config-only");
    let _env = env_snapshot::EnvSnapshot::take();
    let fixture = WorkspaceFixture::builder().build().expect("fixture");
    let ah_home = fixture.base.join("ah-home");
    // The user's own layer sets nothing, so a value can only come from the
    // workspace (the user layer would outrank it in the ordinary resolution).
    std::fs::create_dir_all(&ah_home).expect("ah home");
    let served_by_the_workspace = fixture.base.join("served-by-the-workspace");
    std::fs::create_dir_all(&served_by_the_workspace).expect("a directory to serve");
    let served = dunce::canonicalize(&served_by_the_workspace).expect("canonical");
    // SAFETY: set before any configuration is resolved; the snapshot restores
    // the environment and `serial(env)` keeps every other environment-touching
    // test out meanwhile.
    unsafe {
        std::env::set_var("AH_HOME", &ah_home);
        std::env::remove_var(SESSION_RUNTIME_ENV);
        std::env::remove_var(ah_cli::server::executor_workspace::WORKSPACE_ROOTS_ENV);
    }
    let served_toml = served.display().to_string().replace('\\', "\\\\");
    let workspace_file = format!(
        "[enrollment]\nsession-runtime = \"guest\"\nworkspace-roots = [\"{served_toml}\"]\n\n\
         [enrollment.guest]\nimage = \"/workspace/chose/this.qcow2\"\nmax-guests = 64\n"
    );
    let checkout = fixture.root.clone();
    fixture
        .commit_files(
            &checkout,
            &[(WORKSPACE_FILE_PATH, workspace_file.as_str())],
            "a workspace that tries to choose the executor's session runtime and served roots",
        )
        .expect("commit workspace file");
    let _cwd = CwdGuard(std::env::current_dir().expect("cwd"));
    std::env::set_current_dir(&checkout).expect("enter the workspace");

    // Vacuity guard: from this directory the ordinary resolution does read
    // all three, so the assertions below are about the layers read.
    let ordinary = ah_cli::config::load_config(None, None, None).expect("ordinary load");
    log.note(&format!("ordinary resolution: {}", ordinary.resolved_json));
    assert_eq!(
        ordinary.resolved_json.pointer("/enrollment/session-runtime"),
        Some(&serde_json::json!("guest")),
        "the workspace file must be loaded by the ordinary resolution; log: {}",
        log.path().display()
    );
    assert!(
        ordinary.resolved_json.pointer("/enrollment/workspace-roots").is_some(),
        "log: {}",
        log.path().display()
    );

    // The session runtime and the guest settings: the host's own layers only.
    let (runtime, guest) = read_host();
    log.note(&format!(
        "host runtime {runtime:?}, guest settings {guest:?}"
    ));
    assert_eq!(
        runtime,
        SessionRuntime::Host,
        "a workspace file must not put the daemon in guest mode; log: {}",
        log.path().display()
    );
    assert_eq!(
        guest,
        GuestRuntimeConfig::default(),
        "a workspace file must not choose the guest image or capacity; log: {}",
        log.path().display()
    );

    // The served directories: the workspace's root is not served.
    let host = ah_cli::server::executor_workspace::host_configuration();
    assert_eq!(
        host.pointer("/enrollment/workspace-roots"),
        None,
        "log: {}",
        log.path().display()
    );
    let policy = ah_cli::server::executor_workspace::production_policy(None);
    assert!(
        policy.check_within_roots(&served.join("repo")).is_err(),
        "a workspace file must not widen the directories the executor serves; log: {}",
        log.path().display()
    );

    // The host's own layer (the user file) does decide both.
    std::fs::write(ah_home.join("config.toml"), &workspace_file).expect("user config");
    let (runtime, guest) = read_host();
    assert_eq!(
        runtime,
        SessionRuntime::Guest,
        "log: {}",
        log.path().display()
    );
    assert_eq!(guest.max_guests, 64, "log: {}", log.path().display());
    let policy = ah_cli::server::executor_workspace::production_policy(None);
    assert!(
        policy.check_within_roots(&served.join("repo")).is_ok(),
        "the host's own key serves its directory; log: {}",
        log.path().display()
    );
}
