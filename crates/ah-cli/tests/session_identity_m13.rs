// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13 — "spawn agent sessions as the requesting user, not the service
//! account" verification.
//!
//! Three things are under test, and the first two are only meaningful
//! from inside a real LocalSystem process:
//!
//! 1. **A session spawned via the service runs as the requesting user.**
//!    A throwaway SCM service — registered with a NULL
//!    `lpServiceStartName`, so LocalSystem, exactly as M12 registers the
//!    enrollment daemon — runs `ah server run-as-user`, which spawns a
//!    child that reports its own identity and writes a file. The child
//!    must report the requesting user, and the file must not be owned by
//!    SYSTEM.
//!
//! 2. **A workspace the resolved user cannot read fails closed.** Same
//!    shape, but the workspace carries an explicit deny ACE for the
//!    resolved user. The wrapper must refuse, with a diagnostic naming
//!    both the user and the path, rather than succeeding on the service
//!    account's rights — which it trivially could, since SYSTEM can read
//!    that directory.
//!
//! 3. **The precedence and the fail-closed rules**, which are pure and
//!    run everywhere — those live as unit tests next to the resolver in
//!    `ah_cli::server::session_identity` and in `ah_core::session_identity`.
//!
//! The negative requirement — *no* code path spawns an agent with the
//! service token — is pinned structurally at the single spawn chokepoint
//! by `crates/ah-recorder/tests/m13_service_token_guard.rs`, not here.
//!
//! ## What these tests need, and what they do when they cannot have it
//!
//! * **Administrator rights**, for `CreateServiceW`/`DeleteService`.
//! * **An interactive logon session for the requesting user**, because
//!   M13's credential-free token path duplicates an *existing* session's
//!   token. A headless CI runner with nobody logged on cannot exercise
//!   this and must not pretend to.
//!
//! Both conditions skip through `ci-skip-tracker`, naming exactly what
//! was missing, rather than passing vacuously.

#![allow(clippy::disallowed_methods)]

/// Runs on every platform, elevated or not: the identity resolver's
/// three sources and its fail-closed rule are pure, so they are pinned
/// as unit tests. This case exists so a reader of the M13 suite is told
/// where they are rather than concluding the precedence is untested.
#[test]
fn precedence_and_fail_closed_rules_are_pinned_as_unit_tests() {
    // `ah_cli::server::session_identity::tests` covers:
    //   configuration_wins_and_short_circuits_the_lower_sources
    //   a_local_request_resolves_to_the_requesting_user
    //   a_remote_request_infers_the_workspace_owner_and_says_so
    //   unresolvable_cases_fail_closed_rather_than_falling_back
    // `ah_core::session_identity::tests` covers the spawn guard.
    // Assert the vocabulary those tests depend on has not drifted, so
    // this pointer cannot go stale silently.
    use ah_core::session_identity::SessionIdentitySource;
    assert_eq!(SessionIdentitySource::Configured.tag(), "configured");
    assert_eq!(
        SessionIdentitySource::LocalRequester.tag(),
        "local-requester"
    );
    assert_eq!(
        SessionIdentitySource::InferredFromWorkspace.tag(),
        "inferred-from-workspace"
    );
    assert!(SessionIdentitySource::InferredFromWorkspace.is_inference());
}

#[cfg(windows)]
mod service_spawned_sessions {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use ah_cli::service::{self, ServiceSpec, windows_scm};

    const NEEDS_ADMIN: &str = "requires Administrator rights: registering the throwaway \
         LocalSystem service needs OpenSCManagerW(SC_MANAGER_ALL_ACCESS)";

    /// A throwaway SCM service name, unique per test and per process, so
    /// the suite never touches a real `ah-enrollment-daemon`.
    fn throwaway_service_name(tag: &str) -> String {
        format!("ah-m13-{tag}-{}", std::process::id())
    }

    /// Removes the service on drop so a panicking assertion cannot leave
    /// an SCM registration behind.
    struct ServiceGuard {
        spec: ServiceSpec,
    }

    impl Drop for ServiceGuard {
        fn drop(&mut self) {
            let _ = service::disable(&self.spec);
        }
    }

    /// The account this test is running as, in `DOMAIN\name` form —
    /// i.e. "the requesting user".
    fn requesting_user() -> String {
        use ah_process_output::ReliableOutput;
        let out = std::process::Command::new("whoami").reliable_output().expect("spawn whoami");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Bare account name, without the domain qualifier.
    fn bare(user: &str) -> &str {
        user.rsplit_once('\\').map(|(_, n)| n).unwrap_or(user)
    }

    /// Does the requesting user have an interactive logon session whose
    /// token M13 can duplicate? Without one there is nothing to
    /// duplicate and the credential-free path cannot be exercised.
    fn requester_has_a_logon_session() -> bool {
        use ah_process_output::ReliableOutput;
        // `query user` lists interactive sessions. Its absence, or an
        // empty listing, both mean "cannot tell / nobody logged on".
        let Ok(out) = std::process::Command::new("query").args(["user"]).reliable_output() else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        text.contains(&bare(&requesting_user()).to_lowercase())
    }

    /// Write a `.cmd` file with CRLF line endings (cmd.exe is happier
    /// with them) and return its path.
    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        let text = body.replace('\n', "\r\n");
        std::fs::write(&path, text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        path
    }

    /// Register a throwaway service running as **LocalSystem** — a NULL
    /// `lpServiceStartName`, byte for byte how M12 registers the
    /// enrollment daemon — and have it run `work`.
    ///
    /// ## Why the payload detaches instead of running `work` directly
    ///
    /// A `cmd.exe` payload is not an SCM-aware service: it never calls
    /// `StartServiceCtrlDispatcherW`, so the SCM answers
    /// `ERROR_SERVICE_REQUEST_TIMEOUT` and terminates the service
    /// process. Empirically that termination races the payload — a
    /// script run directly as the ImagePath completed sometimes and was
    /// killed mid-way other times, which is not a foundation to assert
    /// on.
    ///
    /// So the ImagePath is a two-line stub that `start /b`s the real
    /// work as a detached grandchild and exits immediately. The SCM gets
    /// its prompt process exit and has nothing left to kill; the
    /// grandchild inherits the LocalSystem token — which each script
    /// verifies with its own `whoami` before asserting anything — and
    /// runs to completion.
    ///
    /// The identity under test is unaffected by the detachment: what
    /// matters is that the process invoking `ah server run-as-user` holds
    /// the service token, and it does.
    fn run_as_localsystem(tag: &str, dir: &Path, work: &Path) -> ServiceGuard {
        let stub = write_script(
            dir,
            "service-stub.cmd",
            &format!(
                "@echo off\r\nstart \"\" /b cmd.exe /c \"{work}\"\r\nexit /b 0\r\n",
                work = work.display()
            ),
        );
        let name = throwaway_service_name(tag);
        let spec = ServiceSpec {
            name: name.clone(),
            display_name: format!("Agent Harbor M13 probe ({tag})"),
            description: "Throwaway M13 verification service. Safe to delete.".to_string(),
            program: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            args: vec!["/c".to_string(), stub.display().to_string()],
            pid_file: stub.with_extension("pid"),
        };
        let guard = ServiceGuard { spec: spec.clone() };
        // Expected to return an error: the payload never reports
        // RUNNING. The registration and the start both happen anyway,
        // which is all this needs.
        let _ = service::enable(&spec);
        guard
    }

    fn wait_for_file(path: &Path, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(text) = std::fs::read_to_string(path) {
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The owner recorded in a path's security descriptor.
    ///
    /// Deliberately the *production* probe — the same
    /// `GetNamedSecurityInfoW` call M13's identity source 3 uses to infer
    /// a workspace owner — rather than shelling out to
    /// `(Get-Acl …).Owner`. Two reasons: a Windows path interpolated into
    /// a PowerShell literal is a quoting bug waiting to happen, and this
    /// host's PowerShell cannot autoload `Microsoft.PowerShell.Security`
    /// at all, so `Get-Acl` returns an empty string — which would have
    /// made the ownership assertion pass vacuously. `expect` on the
    /// answer keeps that failure mode loud.
    fn owner_of(path: &Path) -> String {
        ah_cli::server::run_as_user::path_owner_account(path).unwrap_or_else(|| {
            panic!(
                "could not read the owner of {}: the ownership assertion must not pass \
                 vacuously",
                path.display()
            )
        })
    }

    fn icacls(args: &[&str]) -> std::process::Output {
        use ah_process_output::ReliableOutput;
        std::process::Command::new("icacls")
            .args(args)
            .reliable_output()
            .expect("spawn icacls")
    }

    fn skip_unless_runnable(test: &str) -> bool {
        if !windows_scm::has_service_control_rights() {
            ci_skip_tracker::record_skipped_test(test, NEEDS_ADMIN);
            return true;
        }
        if !requester_has_a_logon_session() {
            ci_skip_tracker::record_skipped_test(
                test,
                "no interactive logon session for the requesting user: M13 obtains a token \
                 by duplicating an EXISTING session's (WTSQueryUserToken), which needs no \
                 stored credential but does need the user to be logged on. A headless \
                 runner cannot exercise this path and must not pretend to.",
            );
            return true;
        }
        false
    }

    /// M13 verification 1: *a session spawned via the service writes a
    /// file owned by the requesting user, not by SYSTEM.*
    ///
    /// Asserted two ways, because file ownership alone is weaker than it
    /// looks (an elevated token's default owner can be
    /// `BUILTIN\Administrators`): the spawned child also reports its own
    /// `whoami`, which is a direct statement of the identity it ran
    /// under.
    #[test]
    fn a_session_spawned_by_the_service_runs_as_the_requesting_user() {
        if skip_unless_runnable("m13::a_session_spawned_by_the_service_runs_as_the_requesting_user")
        {
            return;
        }
        let tmp = tempfile::tempdir().expect("workspace tempdir");
        let ws = tmp.path();
        let ah = assert_cmd::cargo::cargo_bin("ah");
        let user = requesting_user();

        // The "agent": reports the identity it is running under, the
        // home its profile resolves to, whether the recorder's
        // per-session environment reached it, and writes a workspace
        // file — the four things the deliverables are about.
        let agent = write_script(
            ws,
            "agent.cmd",
            &format!(
                "@echo off\r\n\
                 whoami > \"{ws}\\agent-identity.txt\"\r\n\
                 echo %USERPROFILE% > \"{ws}\\agent-home.txt\"\r\n\
                 echo %AH_M13_RECORDER_ENV_PROBE% > \"{ws}\\agent-env.txt\"\r\n\
                 echo written-by-the-agent > \"{ws}\\agent-wrote.txt\"\r\n",
                ws = ws.display()
            ),
        );

        // The service payload: record that the host really is
        // LocalSystem (otherwise this test would pass vacuously), set a
        // variable the way the recorder sets its MITM-proxy endpoints on
        // the wrapper process, then run the agent through M13's wrapper.
        let payload = write_script(
            ws,
            "payload.cmd",
            &format!(
                "@echo off\r\n\
                 whoami > \"{ws}\\host-identity.txt\"\r\n\
                 set AH_M13_RECORDER_ENV_PROBE=reached-the-agent\r\n\
                 \"{ah}\" server run-as-user --user \"{user}\" \
                 --identity-source local-requester --cwd \"{ws}\" --workspace \"{ws}\" \
                 -- cmd.exe /c \"{agent}\" > \"{ws}\\wrapper-out.txt\" 2>&1\r\n\
                 echo exit=%ERRORLEVEL% >> \"{ws}\\wrapper-out.txt\"\r\n",
                ws = ws.display(),
                ah = ah.display(),
                user = user,
                agent = agent.display()
            ),
        );

        let _guard = run_as_localsystem("runas", ws, &payload);

        let host = wait_for_file(&ws.join("host-identity.txt"), Duration::from_secs(25))
            .expect("the service payload must run and record the identity it ran as");
        assert!(
            host.trim().eq_ignore_ascii_case(r"nt authority\system"),
            "the harness must genuinely be LocalSystem, or this test proves nothing; \
             it reported {host:?}"
        );

        let wrapper_out =
            wait_for_file(&ws.join("wrapper-out.txt"), Duration::from_secs(25)).unwrap_or_default();
        let agent_identity = wait_for_file(&ws.join("agent-identity.txt"), Duration::from_secs(25))
            .unwrap_or_else(|| {
                panic!(
                    "the agent spawned by the LocalSystem service never reported its \
                     identity. wrapper output:\n{wrapper_out}"
                )
            });

        assert!(
            !agent_identity.trim().eq_ignore_ascii_case(r"nt authority\system"),
            "the agent ran as SYSTEM — this is exactly the failure M13 exists to prevent. \
             wrapper output:\n{wrapper_out}"
        );
        assert!(
            agent_identity.trim().eq_ignore_ascii_case(&user),
            "the agent must run as the requesting user {user:?}, but it reported \
             {agent_identity:?}. wrapper output:\n{wrapper_out}"
        );

        let wrote = ws.join("agent-wrote.txt");
        assert!(
            wrote.is_file(),
            "the agent must have written its workspace file. wrapper output:\n{wrapper_out}"
        );
        let owner = owner_of(&wrote);
        assert!(
            !owner.eq_ignore_ascii_case(r"NT AUTHORITY\SYSTEM"),
            "the file the agent wrote is owned by SYSTEM ({owner}), so the session ran with \
             machine privilege after all"
        );

        // Deliverable: "The user's profile is loaded, so agent state lands
        // in their home rather than the service account's." Without
        // `LoadUserProfileW` + `CreateEnvironmentBlock`, `%USERPROFILE%`
        // resolves to `C:\Windows\System32\config\systemprofile` and every
        // agent's `~/.claude`, `~/.codex`, … would be written there.
        let agent_home = wait_for_file(&ws.join("agent-home.txt"), Duration::from_secs(25))
            .expect("the agent must report the home its environment resolves to");
        let agent_home = agent_home.trim();
        assert!(
            !agent_home.to_lowercase().contains("systemprofile"),
            "the agent's %USERPROFILE% is the service account's hive ({agent_home:?}); the \
             user's profile was not loaded, so agent state would land in the wrong home"
        );
        assert!(
            agent_home.to_lowercase().contains(&bare(&user).to_lowercase()),
            "the agent's %USERPROFILE% ({agent_home:?}) must be the resolved user's home"
        );

        // The recorder sets its per-session variables (the mocked-LLM
        // proxy endpoints above all) on the wrapper process. If the
        // wrapper replaced the environment wholesale with the user's
        // profile block, the agent would silently lose them and reach the
        // real provider.
        let agent_env = wait_for_file(&ws.join("agent-env.txt"), Duration::from_secs(25))
            .expect("the agent must report what it saw of the recorder's environment");
        assert_eq!(
            agent_env.trim(),
            "reached-the-agent",
            "the per-session environment the recorder set on the wrapper must reach the agent"
        );
    }

    /// M13 verification 2: *a session whose resolved user cannot read the
    /// workspace fails with the diagnostic rather than succeeding with
    /// elevated rights.*
    ///
    /// The distinction matters: the LocalSystem host **can** read the
    /// denied directory, so a wrapper that checked readability as itself
    /// rather than as the resolved user would sail straight through.
    #[test]
    fn a_workspace_the_resolved_user_cannot_read_fails_closed() {
        if skip_unless_runnable("m13::a_workspace_the_resolved_user_cannot_read_fails_closed") {
            return;
        }
        let tmp = tempfile::tempdir().expect("workspace tempdir");
        let root = tmp.path();
        let ws = root.join("denied-workspace");
        std::fs::create_dir(&ws).expect("create the denied workspace");
        let ah = assert_cmd::cargo::cargo_bin("ah");
        let user = requesting_user();

        // An explicit deny ACE beats every allow, including the ones an
        // Administrators membership would otherwise supply. SYSTEM is
        // untouched, so the host can still read the directory — which is
        // the whole point of the case.
        let denied = icacls(&[
            &ws.display().to_string(),
            "/deny",
            &format!("{user}:(OI)(CI)(F)"),
        ]);
        assert!(
            denied.status.success(),
            "icacls /deny failed: {}{}",
            String::from_utf8_lossy(&denied.stdout),
            String::from_utf8_lossy(&denied.stderr)
        );

        let agent = write_script(
            root,
            "agent.cmd",
            &format!(
                "@echo off\r\necho the-agent-must-not-run > \"{root}\\agent-ran.txt\"\r\n",
                root = root.display()
            ),
        );
        let payload = write_script(
            root,
            "payload.cmd",
            &format!(
                "@echo off\r\n\
                 whoami > \"{root}\\host-identity.txt\"\r\n\
                 \"{ah}\" server run-as-user --user \"{user}\" \
                 --identity-source local-requester --workspace \"{ws}\" \
                 -- cmd.exe /c \"{agent}\" > \"{root}\\wrapper-out.txt\" 2>&1\r\n\
                 echo exit=%ERRORLEVEL% >> \"{root}\\wrapper-out.txt\"\r\n",
                root = root.display(),
                ws = ws.display(),
                ah = ah.display(),
                user = user,
                agent = agent.display()
            ),
        );

        let _guard = run_as_localsystem("failclosed", root, &payload);

        let host = wait_for_file(&root.join("host-identity.txt"), Duration::from_secs(25))
            .expect("the service payload must run");
        assert!(
            host.trim().eq_ignore_ascii_case(r"nt authority\system"),
            "the harness must genuinely be LocalSystem; it reported {host:?}"
        );
        // The host CAN read the denied directory — proving the refusal
        // below is about the resolved user, not about the path being
        // unreadable to everyone.
        assert!(
            std::fs::read_dir(&ws).is_ok(),
            "this test only means something if the elevated harness can still read the \
             workspace the resolved user cannot"
        );

        let wrapper_out = wait_for_file(&root.join("wrapper-out.txt"), Duration::from_secs(25))
            .expect("the wrapper must report why it refused");

        assert!(
            !root.join("agent-ran.txt").exists(),
            "the agent ran despite the resolved user being unable to read the workspace. \
             wrapper output:\n{wrapper_out}"
        );
        assert!(
            wrapper_out.contains(bare(&user)),
            "the diagnostic must name the user it refused for. Got:\n{wrapper_out}"
        );
        assert!(
            wrapper_out.contains("denied-workspace"),
            "the diagnostic must name the path. Got:\n{wrapper_out}"
        );
        assert!(
            wrapper_out.contains("Failing closed"),
            "the diagnostic must say it is refusing rather than degrading. Got:\n{wrapper_out}"
        );

        // Restore access so the tempdir can be removed.
        let _ = icacls(&[&ws.display().to_string(), "/remove:d", &user]);
    }
}
