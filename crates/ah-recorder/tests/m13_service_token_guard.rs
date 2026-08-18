// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13 — the negative test: **no code path the service-hosted daemon
//! uses spawns an agent with the service token.**
//!
//! This is deliberately not a grep over call sites. A grep is defeated
//! by the next call site somebody adds; what is tested here is the place
//! the daemon's agent processes are actually born.
//!
//! `PassthroughRecorder::start` is that place *for the enrollment
//! daemon*. Its two backends — `spawn_pty_backend` on Unix,
//! `spawn_piped_backend` on Windows — are private, mutually exclusive by
//! `cfg` and reached only through `start`, and
//! `InVmLocalServices::execute_agent` is the daemon's sole agent-spawn
//! path: it builds a `PassthroughRecorderConfig` and hands it straight to
//! `start`. Every other child the daemon creates is a non-agent helper
//! (`git`, `drop-privs-exec`, `read-workspace-file`,
//! `collect-output-files`, `native-session-events`). So a guard in
//! `start` covers every present *and future* recorder caller without
//! enumerating any of them, and it is the token boundary that matters:
//! anything the wrapper's child goes on to spawn (an ACP agent, a tool
//! command) inherits the *resolved user's* token, not the service's.
//!
//! **Scope, stated precisely because the guarantee depends on it.** The
//! repository has other ways to create an agent process, and they do NOT
//! pass through this chokepoint — `ah agent record`'s non-headless path
//! (`ah_tui::record::execute` → `PtyRecorder::spawn`), `ah agent start`
//! (`ah_agents::traits::AgentExecutor::{exec,launch}`), the ACP stack
//! (`ah_agents::agent_init::spawn_and_initialize`), `ah ask`
//! (`parallel_query::run_agent_command`), the `llm-api-proxy`
//! request-capture wrapper, the macOS sandbox daemon, the
//! `ah-static-inject` ptrace forks, credential-login flows and version
//! probes. None of them is reachable from the M12 service today — the
//! service runs `ah server enrollment-agent`, whose only agent path is
//! `execute_agent` — so there is no live hole. But "a call site added
//! tomorrow is covered without being named" is true of recorder callers,
//! not of the whole tree: a *new* service-hosted entry point that spawned
//! an agent through one of the paths above would not be refused. See
//! M13's Outstanding Tasks.
//!
//! The three cases below are the whole invariant:
//!
//! 1. A service-account process with no resolved identity is **refused**,
//!    and no child is created.
//! 2. The same process **with** a resolved identity proceeds normally —
//!    proving the refusal is about the missing decision, not a blanket
//!    ban, and that nothing else about the spawn changed.
//! 3. An ordinary (non-service) process is untouched, which is what
//!    keeps every pre-existing spawn — a developer's `ah task`, CI, the
//!    entire Unix path — behaving exactly as it did.
//!
//! The service token is simulated through
//! [`ah_core::session_identity::FORCE_SERVICE_ACCOUNT_ENV`], a seam that
//! is one-directional by construction: it can only make a non-service
//! process *claim* to be a service, never the reverse, so it cannot be
//! used to disable the guard. (`ah-core`'s own
//! `the_force_override_can_only_tighten_never_relax` pins that.) Without
//! it this invariant would only be observable from inside a Windows
//! service running as SYSTEM, and a test that can only run as SYSTEM is
//! a test that does not run.

use std::sync::{Arc, Mutex};

use ah_core::session_identity::{
    FORCE_SERVICE_ACCOUNT_ENV, ResolvedSessionIdentity, SessionIdentitySource, SpawnIdentity,
};
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};

/// Sets `AH_M13_FORCE_SERVICE_ACCOUNT=1` for the duration of a test and
/// restores the previous value.
struct ForcedServiceAccount {
    previous: Option<std::ffi::OsString>,
}

impl ForcedServiceAccount {
    fn engage() -> Self {
        let previous = std::env::var_os(FORCE_SERVICE_ACCOUNT_ENV);
        unsafe { std::env::set_var(FORCE_SERVICE_ACCOUNT_ENV, "1") };
        Self { previous }
    }
}

impl Drop for ForcedServiceAccount {
    fn drop(&mut self) {
        unsafe {
            match self.previous.as_ref() {
                Some(value) => std::env::set_var(FORCE_SERVICE_ACCOUNT_ENV, value),
                None => std::env::remove_var(FORCE_SERVICE_ACCOUNT_ENV),
            }
        }
    }
}

/// A recorder config that runs a trivial, instantly-exiting child and
/// captures its output — the shape `execute_agent` builds, minus the
/// agent.
fn probe_config(marker: &str, output: Arc<Mutex<Vec<u8>>>) -> PassthroughRecorderConfig {
    #[cfg(windows)]
    let (command, args) = (
        "cmd.exe".to_string(),
        vec!["/c".to_string(), format!("echo {marker}")],
    );
    #[cfg(not(windows))]
    let (command, args) = (
        "/bin/sh".to_string(),
        vec!["-c".to_string(), format!("echo {marker}")],
    );
    PassthroughRecorderConfig {
        command,
        args,
        output_buffer: Some(output),
        ..Default::default()
    }
}

/// Case 1 — the invariant itself.
#[tokio::test]
#[serial_test::serial(m13_force_service_account)]
async fn a_service_account_may_not_spawn_without_a_resolved_identity() {
    let _forced = ForcedServiceAccount::engage();
    let output = Arc::new(Mutex::new(Vec::new()));
    let config = probe_config("m13-must-not-run", output.clone());

    let local = tokio::task::LocalSet::new();
    let outcome = local.run_until(async move { PassthroughRecorder::start(config).await }).await;
    let err = match outcome {
        // `PassthroughRecorder` is not `Debug`, so this cannot be an
        // `expect_err`.
        Ok(_) => panic!(
            "a process holding a machine service token must not be able to spawn an agent \
             without first resolving the identity it should run as"
        ),
        Err(err) => err,
    };

    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("service token"),
        "the refusal must name the problem, not fail opaquely: {rendered}"
    );
    assert!(
        rendered.contains("S-1-5-18"),
        "the refusal must name the account it refused: {rendered}"
    );
    assert!(
        rendered.contains("agent-session-user"),
        "the refusal must point the operator at the fix: {rendered}"
    );
    assert!(
        output.lock().expect("output buffer").is_empty(),
        "the refusal must happen BEFORE the child is created — any captured output means a \
         process ran with the service token"
    );
}

/// Case 2 — the refusal is about the missing decision, not about
/// spawning. With an identity resolved, the same config runs, produces
/// the same output, and exits 0.
#[tokio::test]
#[serial_test::serial(m13_force_service_account)]
async fn a_service_account_with_a_resolved_identity_spawns_normally() {
    let _forced = ForcedServiceAccount::engage();
    let output = Arc::new(Mutex::new(Vec::new()));
    let mut config = probe_config("m13-resolved", output.clone());
    config.spawn_identity = SpawnIdentity::RunAs(ResolvedSessionIdentity::new(
        "some-resolved-user",
        SessionIdentitySource::Configured,
        None,
    ));

    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(async move {
            let mut recorder = PassthroughRecorder::start(config).await?;
            recorder.run().await
        })
        .await
        .expect("a resolved identity is exactly what the guard asks for");

    assert_eq!(
        result.exit_status.code,
        Some(0),
        "child must have run and exited 0"
    );
    let captured = String::from_utf8_lossy(&output.lock().expect("output buffer")).to_string();
    assert!(
        captured.contains("m13-resolved"),
        "the child must have produced its output unchanged; got {captured:?}"
    );
}

/// Case 3 — the "everything that worked before still works" half. An
/// ordinary process spawning as itself is the overwhelmingly common
/// case and must be completely unaffected by M13.
#[tokio::test]
#[serial_test::serial(m13_force_service_account)]
async fn an_ordinary_process_still_inherits_its_own_token() {
    // Deliberately does NOT engage the forced service account.
    assert!(
        std::env::var_os(FORCE_SERVICE_ACCOUNT_ENV).is_none(),
        "this case must observe the real, unforced answer"
    );
    let output = Arc::new(Mutex::new(Vec::new()));
    let config = probe_config("m13-inherit", output.clone());
    assert_eq!(
        config.spawn_identity,
        SpawnIdentity::InheritCallerToken,
        "inheriting the caller's token must remain the default"
    );

    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(async move {
            let mut recorder = PassthroughRecorder::start(config).await?;
            recorder.run().await
        })
        .await
        .expect("an ordinary process spawning a child as itself must be unaffected by M13");

    assert_eq!(result.exit_status.code, Some(0));
    let captured = String::from_utf8_lossy(&output.lock().expect("output buffer")).to_string();
    assert!(captured.contains("m13-inherit"), "got {captured:?}");
}
