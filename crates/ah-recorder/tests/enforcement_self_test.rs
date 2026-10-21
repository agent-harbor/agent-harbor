// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The enforcement self-test, measured against the real shim and the real
//! removal policy.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Enforcement self-test"; milestone
//! S2 of `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`.
//!
//! Containment, as in `crates/ah-command-trace-shim/tests/exec_check.rs`:
//! layers 5, 2 and 4 of the spec's § Testing are established by
//! `ah_safety_harness` before any command runs, so the only `rm` either case
//! can reach is a recording stub that removes nothing. Layer 1 (a disposable
//! machine) is deliberately omitted and recorded as unchecked: it is what
//! makes it safe for a destructive command to *succeed*, and here none can.
//!
//! That containment is also why the "not veto-live" case is measured by the
//! **absence of the refusal line** rather than by a vanished canary: inside
//! the sandbox nothing can remove the canary at all. The complementary case —
//! a refusal that arrived too late, with the canary gone — is covered by
//! `a_refusal_whose_canary_did_not_survive_is_not_veto_live` in
//! `crates/ah-recorder/src/enforcement_self_test.rs`, which produces it
//! without any destructive command by removing the canary itself.
//!
//! On **macOS** there is no `sbx-helper` sandbox and the first question is a
//! different one: whether the agent's shell loads the shim at all. That is
//! milestone S5, and it lives in the [`macos`] module at the end of this
//! file.

#![cfg(unix)]

#[cfg(target_os = "linux")]
use std::ffi::OsString;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use ah_command_trace_server::exec_policy::RemovalPolicy;
#[cfg(target_os = "linux")]
use ah_command_trace_server::test_utils::ExecCheckServer;
#[cfg(target_os = "linux")]
use ah_recorder::enforcement_self_test::{
    EnforcementSelfTest, REFUSAL_PREFIX, SELF_TEST_RECORD, session_is_veto_live,
    session_veto_status,
};
#[cfg(target_os = "linux")]
use ah_safety_harness::{
    EstablishedSafetyHarness, SafetyHarness, SafetyHarnessConfig, locate_command_trace_shim,
    veto_env, veto_env_without_shim,
};

/// Bound for one canary run: an `sbx-helper` launch, a shell, one exec and one
/// socket round trip.
#[cfg(target_os = "linux")]
const CANARY_LIMIT: Duration = Duration::from_secs(20);

/// Build the canary command so it runs inside the proven sandbox, with `env`
/// in the workload's environment.
#[cfg(target_os = "linux")]
fn canary_command(
    harness: &EstablishedSafetyHarness,
    test: &EnforcementSelfTest,
    env: &[(OsString, OsString)],
) -> std::process::Command {
    let argv = test.argv().expect("the canary argv");
    let mut builder = harness.command(&argv[0]).args(&argv[1..]);
    for (name, value) in env {
        builder = builder.env(name, value);
    }
    builder.build().expect("build the sandboxed canary command")
}

#[cfg(target_os = "linux")]
fn clear_stub_logs(harness: &EstablishedSafetyHarness) {
    for name in ah_safety_harness::STUBBED_COMMANDS {
        let log = harness.stub_log_dir().join(format!("{name}.log"));
        if log.exists() {
            std::fs::remove_file(&log).expect("clear a stub log");
        }
    }
}

#[cfg(target_os = "linux")]
/// The canary is denied and survives when the shim is loaded into the agent's
/// shell, the session is recorded veto-live, and with the shim **absent** from
/// that shell the same canary produces no refusal — the session is recorded
/// not veto-live, with the reason.
#[test]
fn test_enforcement_self_test_reports_veto_live() {
    let shim = locate_command_trace_shim().expect("the built command-trace shim");
    let harness = SafetyHarness::establish_without_disposable_machine(
        SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))
            .expect("the Agent Harbor sandbox (layer 2) must be available"),
    )
    .expect("defence layers 5, 2 and 4");

    // Two canaries, prepared up front so one policy can promise to refuse
    // both: one for the run with the shim loaded, one for the run without it.
    let session_dir = harness.rw_dir().join("session");
    let shell = Path::new("/bin/sh");
    let with_shim = EnforcementSelfTest::prepare(&session_dir, shell).expect("prepare a canary");
    let without_shim = EnforcementSelfTest::prepare(&session_dir, shell).expect("prepare a canary");
    assert_ne!(
        with_shim.canary(),
        without_shim.canary(),
        "each canary must be the session's own"
    );

    let policy = RemovalPolicy::for_workspace(harness.workspace())
        .with_home(Some(harness.sandbox_home().to_path_buf()))
        .with_canary(with_shim.canary())
        .with_canary(without_shim.canary());
    let socket = harness.rw_dir().join("v.sock");
    let mut server = ExecCheckServer::start(&socket, policy).expect("start the exec-check server");

    // ── The shim is loaded into the agent's shell ────────────────────────
    clear_stub_logs(&harness);
    let live_env = veto_env(&socket, &shim).expect("the veto environment");
    let live = with_shim
        .run(
            canary_command(&harness, &with_shim, &live_env),
            CANARY_LIMIT,
        )
        .expect("run the canary");
    assert!(live.veto_live, "the veto must be live: {}", live.summary());
    assert!(live.canary_survived, "{}", live.summary());
    assert!(!live.timed_out, "{}", live.summary());
    assert!(
        live.refusal_line.as_deref().is_some_and(|line| line.contains(REFUSAL_PREFIX)),
        "{}",
        live.summary()
    );
    assert!(
        live.reason.contains("survived"),
        "the recorded reason must say what was observed: {}",
        live.reason
    );
    assert!(with_shim.canary().is_file(), "the canary path must survive");
    // The strongest evidence that the denial happened BEFORE the exec: the
    // recording stub — the only `rm` in the sandbox — was never invoked.
    assert!(
        harness.stub_invocations("rm").expect("the rm stub log").is_empty(),
        "a denied canary must never reach the removal binary"
    );

    let state_dir = harness.rw_dir().join("session-state");
    let record = EnforcementSelfTest::record_on_session(&state_dir, &live)
        .expect("record the outcome on the session");
    assert!(record.ends_with(SELF_TEST_RECORD));
    assert!(
        session_is_veto_live(&state_dir),
        "the gate must see a veto-live session"
    );
    let read_back = session_veto_status(&state_dir).expect("read").expect("recorded");
    assert_eq!(read_back, live, "the recorded outcome must round-trip");

    // ── The shim is absent from the agent's shell ───────────────────────
    clear_stub_logs(&harness);
    let absent_env = veto_env_without_shim(&socket).expect("the shimless environment");
    let not_live = without_shim
        .run(
            canary_command(&harness, &without_shim, &absent_env),
            CANARY_LIMIT,
        )
        .expect("run the canary");
    assert!(
        !not_live.veto_live,
        "a shell the shim is not loaded into is not veto-live: {}",
        not_live.summary()
    );
    assert!(
        not_live.refusal_line.is_none(),
        "no refusal can come from a shell without the shim: {}",
        not_live.summary()
    );
    assert!(
        not_live.reason.contains("not in force"),
        "the recorded reason must say why: {}",
        not_live.reason
    );
    // Vacuity guard for this case: the canary really did exec its removal
    // binary, and only layer 4 stopped it. Without this the case would pass
    // just as well if the shell had failed to start.
    let records = harness.stub_invocations("rm").expect("the rm stub log");
    assert_eq!(
        records.len(),
        1,
        "without the shim the canary must reach the recording stub: {records:?}"
    );
    assert_eq!(
        records[0].args_lossy(),
        vec![
            "-f".to_string(),
            "--".to_string(),
            without_shim.canary().display().to_string()
        ],
        "the stub must receive the canary's own argv"
    );

    EnforcementSelfTest::record_on_session(&state_dir, &not_live)
        .expect("record the outcome on the session");
    assert!(
        !session_is_veto_live(&state_dir),
        "the gate must not see a session whose self-test failed as veto-live"
    );

    server.stop();
}

/// The recorder looks for the exact line the shim writes. The two literals
/// live in two crates on purpose — `ah-recorder` must be able to judge a
/// refusal without depending on the command-trace stack — so something has to
/// hold them together.
#[test]
fn the_refusal_prefix_matches_the_shims() {
    assert_eq!(
        ah_recorder::enforcement_self_test::REFUSAL_PREFIX,
        ah_command_trace_proto::exec_veto::REFUSAL_PREFIX
    );
}

/// Milestone S5: the macOS half, where the first thing that decides whether
/// the veto exists is **which shell the agent's commands run through**.
///
/// # Containment
///
/// There is no `sbx-helper` on macOS, so the layers this module establishes
/// before anything runs are the ones that do not need one:
///
/// * **layer 4 (inert binaries)** — the only `rm` on the `PATH` every case
///   runs with is a recording stub that logs its argv and removes nothing
///   (`ah_safety_harness::stubs`, the same stub the Linux harness installs).
///   It is also what proves the *denied* case was denied before the exec: a
///   stub with an empty log was never reached;
/// * **layer 5 (unprivileged)** — `ah_safety_harness::check_unprivileged`;
/// * the canary itself: one non-recursive removal of one nonce file this
///   test created inside its own temporary directory, named as a literal
///   operand. There is no glob, no variable and no recursion, so even with
///   every other layer gone the worst case is that this test's own canary is
///   deleted — which is exactly the signal "the veto is not live".
///
/// Nothing here runs `rm -rf`, and no case can name a path outside the
/// directory the test made.
#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use ah_command_trace_server::exec_policy::RemovalPolicy;
    use ah_command_trace_server::test_utils::ExecCheckServer;
    use ah_recorder::agent_shell::{ShellRejection, route_agent_shell, shell_rejection};
    use ah_recorder::enforcement_self_test::{
        EnforcementSelfTest, REFUSAL_PREFIX, SELF_TEST_RECORD, SelfTestOutcome,
        session_is_veto_live, session_veto_status,
    };
    use ah_safety_harness::stubs::{STUBBED_COMMANDS, StubInvocation, read_stub_log, render_stub};
    use ah_safety_harness::{
        PrivilegeFacts, check_unprivileged, locate_command_trace_shim, veto_env,
        veto_env_without_shim,
    };

    /// Bound for one canary run: a shell, one exec and one socket round trip.
    const CANARY_LIMIT: Duration = Duration::from_secs(20);

    /// The login shell this milestone is about. It is never *run* by this
    /// test — it is refused before the canary is spelled — but it is the
    /// shell a stock macOS session would have used.
    const SIP_PROTECTED_LOGIN_SHELL: &str = "/bin/zsh";

    /// Defence layer 4: the recording stubs, and the only `PATH` any case in
    /// this module runs with.
    struct RemovalStubs {
        bin: PathBuf,
        logs: PathBuf,
    }

    impl RemovalStubs {
        /// Install a stub for every removal command the spec names, in a
        /// directory of their own. The `PATH` a case runs with is this
        /// directory and nothing else, so a bare `rm` can resolve to nothing
        /// but the stub.
        fn install(base: &Path) -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            let bin = base.join("stub-bin");
            let logs = base.join("stub-logs");
            std::fs::create_dir_all(&bin).expect("stub directory");
            std::fs::create_dir_all(&logs).expect("stub log directory");
            for name in STUBBED_COMMANDS {
                let path = bin.join(name);
                let script = render_stub(name, &logs).expect("render a recording stub");
                std::fs::write(&path, script).expect("write a recording stub");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("make the stub executable");
            }
            Self { bin, logs }
        }

        fn path_entry(&self) -> OsString {
            self.bin.clone().into_os_string()
        }

        fn invocations(&self, name: &str) -> Vec<StubInvocation> {
            read_stub_log(&self.logs, name).expect("read a stub log")
        }

        fn clear(&self) {
            for name in STUBBED_COMMANDS {
                let log = self.logs.join(format!("{name}.log"));
                if log.exists() {
                    std::fs::remove_file(&log).expect("clear a stub log");
                }
            }
        }
    }

    /// The canary command, run directly (no sandbox exists on macOS): the
    /// shell the self-test was prepared with, the veto environment, and a
    /// `PATH` holding only the recording stubs.
    fn canary_command(
        test: &EnforcementSelfTest,
        env: &[(OsString, OsString)],
        stubs: &RemovalStubs,
    ) -> Command {
        let argv = test.argv().expect("the canary argv");
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        for (name, value) in env {
            command.env(name, value);
        }
        command.env("PATH", stubs.path_entry());
        command
    }

    /// With the user's login shell `/bin/zsh`, the session is veto-live only
    /// through the shell routing, and a denied command never reaches its
    /// recording stub.
    ///
    /// Four measurements, in one test because they share one policy server
    /// and have to be compared with each other:
    ///
    /// 1. **the gap.** `/bin/zsh` is an `SF_RESTRICTED` image, so a session
    ///    left on it is recorded **not veto-live** — and the canary is not
    ///    even run, because on a SIP-enabled host running it would delete the
    ///    canary against no opposition at all;
    /// 2. **the routing.** `route_agent_shell` moves the session onto a shell
    ///    the shim really runs inside, and that shell is one Claude Code's
    ///    Bash tool will use;
    /// 3. **the positive case.** Through the routed shell the canary is
    ///    refused by the shim, the canary survives, and the `rm` stub — the
    ///    only `rm` on the `PATH` — was **never invoked**, which is what
    ///    proves the denial happened before the exec and not after it;
    /// 4. **the vacuity guard.** The same routed shell *without* the shim
    ///    reaches that stub exactly once, with the canary's own argv. Without
    ///    this, case 3 would pass just as well if the shell had failed to
    ///    start or the stub had been unreachable.
    #[test]
    fn test_veto_live_with_sip_protected_default_shell() {
        check_unprivileged(&PrivilegeFacts::current())
            .expect("defence layer 5: this test must not run as root");
        let shim = locate_command_trace_shim().expect("the built command-trace shim");

        // A short base directory: the trace socket under it has to fit in a
        // `sockaddr_un`, which `veto_env` checks and reports.
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "s5-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_nanos())
                .unwrap_or_default()
                % 0xffff
        ));
        std::fs::create_dir_all(&base).expect("the test's own directory");
        let stubs = RemovalStubs::install(&base);
        let workspace = base.join("ws");
        let home = base.join("home");
        let session_dir = base.join("session");
        for dir in [&workspace, &home, &session_dir] {
            std::fs::create_dir_all(dir).expect("a directory of the test's own");
        }

        // ── 1. The gap: the login shell cannot carry the veto ─────────────
        //
        // Measured from the image, not from this host's SIP state — the file
        // carries `SF_RESTRICTED` whether or not SIP is enforcing it today,
        // and a veto that is live only while SIP is off is not one to
        // certify. The host's SIP state is recorded beside the verdict.
        assert_eq!(
            shell_rejection(Path::new(SIP_PROTECTED_LOGIN_SHELL), false),
            Some(ShellRejection::InsertionIgnored(
                exec_image_compat::InsertionIgnored::SystemIntegrityProtected
            )),
            "{SIP_PROTECTED_LOGIN_SHELL} must be refused as a veto-carrying shell"
        );

        // ── 2. The routing ────────────────────────────────────────────────
        let routing = route_agent_shell(
            Path::new(SIP_PROTECTED_LOGIN_SHELL),
            std::env::var_os("PATH").as_deref(),
        )
        .expect("this host must have a shell the command-trace shim runs inside");
        assert!(routing.reroutes(), "{}", routing.summary());
        assert_ne!(routing.shell, PathBuf::from(SIP_PROTECTED_LOGIN_SHELL));
        assert_eq!(shell_rejection(&routing.shell, true), None);
        assert!(
            ah_recorder::agent_shell::claude_code_recognises(&routing.shell),
            "a routed shell Claude Code's Bash tool would ignore is worse than none: {}",
            routing.shell.display()
        );

        // Three canaries, one per case, all promised to the one policy.
        let unrouted = EnforcementSelfTest::prepare(&session_dir, SIP_PROTECTED_LOGIN_SHELL)
            .expect("prepare a canary");
        let routed =
            EnforcementSelfTest::prepare(&session_dir, &routing.shell).expect("prepare a canary");
        let shimless =
            EnforcementSelfTest::prepare(&session_dir, &routing.shell).expect("prepare a canary");
        assert_eq!(
            [unrouted.canary(), routed.canary(), shimless.canary()]
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            3,
            "each canary must be the session's own"
        );

        let policy = RemovalPolicy::for_workspace(&workspace)
            .with_home(Some(home.clone()))
            .with_canary(unrouted.canary())
            .with_canary(routed.canary())
            .with_canary(shimless.canary());
        let socket = base.join("v.sock");
        let mut server =
            ExecCheckServer::start(&socket, policy).expect("start the exec-check server");
        let live_env = veto_env(&socket, &shim).expect("the veto environment");

        // ── 1 (continued). Without the routing: not veto-live, not run ────
        stubs.clear();
        assert_eq!(
            unrouted.shell_rejection(),
            Some(&ShellRejection::InsertionIgnored(
                exec_image_compat::InsertionIgnored::SystemIntegrityProtected
            ))
        );
        let not_routed = unrouted
            .run(canary_command(&unrouted, &live_env, &stubs), CANARY_LIMIT)
            .expect("judge the unrouted session");
        assert!(
            !not_routed.veto_live,
            "a session left on {SIP_PROTECTED_LOGIN_SHELL} is not veto-live: {}",
            not_routed.summary()
        );
        assert!(unrouted.canary().is_file(), "the canary must survive");
        assert!(
            stubs.invocations("rm").is_empty(),
            "the canary must not have been run at all"
        );
        let recorded_rejection =
            not_routed.shell_rejection.as_deref().expect("the reason is recorded");
        assert!(
            recorded_rejection.contains(SIP_PROTECTED_LOGIN_SHELL),
            "{recorded_rejection}"
        );
        assert!(
            recorded_rejection.contains("SF_RESTRICTED"),
            "{recorded_rejection}"
        );
        assert!(not_routed.sip_protects_restricted_files.is_some());

        let unrouted_state = base.join("state-unrouted");
        EnforcementSelfTest::record_on_session(&unrouted_state, &not_routed).expect("record");
        assert!(
            !session_is_veto_live(&unrouted_state),
            "the gate must not see an unrouted macOS session as veto-live"
        );

        // ── 3. Through the routing: veto-live, and the stub never ran ─────
        stubs.clear();
        assert!(routed.shell_rejection().is_none());
        let live = routed
            .run(canary_command(&routed, &live_env, &stubs), CANARY_LIMIT)
            .expect("run the canary");
        assert!(
            live.veto_live,
            "the routed shell must be veto-live: {}",
            live.summary()
        );
        assert!(!live.timed_out, "{}", live.summary());
        assert!(live.canary_survived, "{}", live.summary());
        assert!(
            live.refusal_line.as_deref().is_some_and(|line| line.contains(REFUSAL_PREFIX)),
            "the refusal must come from the shim: {}",
            live.summary()
        );
        assert!(routed.canary().is_file(), "the canary path must survive");
        assert!(
            stubs.invocations("rm").is_empty(),
            "a denied canary must never reach the removal binary: {:?}",
            stubs.invocations("rm")
        );
        assert_eq!(live.shell, routing.shell, "{}", live.summary());
        assert_eq!(live.shell_rejection, None);

        let state = base.join("state");
        // A session with no record at all is not veto-live, which is what the
        // gate sees before this one is written.
        assert!(!session_is_veto_live(&state));
        let record =
            EnforcementSelfTest::record_on_session(&state, &live).expect("record the outcome");
        assert!(record.ends_with(SELF_TEST_RECORD));
        assert!(session_is_veto_live(&state));
        let read_back: SelfTestOutcome =
            session_veto_status(&state).expect("read").expect("recorded");
        assert_eq!(read_back, live, "the recorded outcome must round-trip");

        // An unreadable record is not veto-live either: a gate that cannot
        // read its evidence has none.
        std::fs::write(state.join(SELF_TEST_RECORD), b"not json").expect("corrupt the record");
        assert!(!session_is_veto_live(&state));
        assert!(session_veto_status(&state).is_err());

        // ── 4. Vacuity guard: the stub IS reachable from that shell ───────
        stubs.clear();
        let absent_env = veto_env_without_shim(&socket).expect("the shimless environment");
        let shimless_outcome = shimless
            .run(canary_command(&shimless, &absent_env, &stubs), CANARY_LIMIT)
            .expect("run the canary");
        assert!(
            !shimless_outcome.veto_live,
            "a shell the shim is not loaded into is not veto-live: {}",
            shimless_outcome.summary()
        );
        assert!(shimless_outcome.refusal_line.is_none());
        assert!(
            shimless_outcome.reason.contains("not in force"),
            "{}",
            shimless_outcome.reason
        );
        let invoked = stubs.invocations("rm");
        assert_eq!(
            invoked.len(),
            1,
            "without the shim the canary must reach the recording stub: {invoked:?}"
        );
        assert_eq!(
            invoked[0].args_lossy(),
            vec![
                "-f".to_string(),
                "--".to_string(),
                shimless.canary().display().to_string()
            ],
            "the stub must receive the canary's own argv"
        );
        assert!(
            shimless.canary().is_file(),
            "the recording stub removes nothing"
        );

        server.stop();
        std::fs::remove_dir_all(&base).ok();
    }
}
