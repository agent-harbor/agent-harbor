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

    server.stop().expect("stop the exec-check server");
}

#[cfg(target_os = "linux")]
/// The propagation self-test's **second** verdict, measured against the real
/// shim and the real removal policy.
///
/// With the shim loaded into the agent's shell every present inline-shell
/// route — `sh`/`bash`/`zsh`/`dash -c`, `/bin/sh -c`, each again through
/// `env -i` and `env -u LD_PRELOAD` — has its own canary refused with the
/// nonce intact, and the session is propagation-live. With the shim **absent**
/// from that shell the same routes are not checked, the verdict is negative,
/// and it names the route that failed.
///
/// Host-safe by construction, as H1's deliverable requires: every route's
/// removal names the harness's **recording stub** by absolute path (a bare
/// `rm` is forbidden here, because `env -i` clears `PATH` and `execvp`'s
/// default search path is `/bin:/usr/bin`), every operand is that route's own
/// nonce file under the harness's read-write directory, and layers 5, 2 and 4
/// are established before anything runs.
///
/// @tag safety-prompts
/// @spec specs/Agent-Safety-Prompts.md § "Enforcement self-test"
#[test]
fn the_propagation_self_test_reports_propagation_live() {
    use ah_recorder::propagation_self_test::{PropagationSelfTest, PropagationSelfTestConfig};

    let shim = locate_command_trace_shim().expect("the built command-trace shim");
    let harness = SafetyHarness::establish_without_disposable_machine(
        SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))
            .expect("the Agent Harbor sandbox (layer 2) must be available"),
    )
    .expect("defence layers 5, 2 and 4");

    // The only `rm` either leg may reach: layer 4's recording stub, named by
    // absolute path so no `PATH` decides it.
    let stub_rm = harness.stub_dir().join("rm");
    assert!(stub_rm.is_file(), "{} must be the stub", stub_rm.display());

    let shell = Path::new("/bin/sh");
    let armed_dir = harness.rw_dir().join("propagation-armed");
    let shimless_dir = harness.rw_dir().join("propagation-shimless");
    let armed = PropagationSelfTest::prepare(&PropagationSelfTestConfig {
        canary_dir: &armed_dir,
        agent_shell: shell,
        search_path: None,
        removal_program: Some(&stub_rm),
    })
    .expect("plan the routes");
    let shimless = PropagationSelfTest::prepare(&PropagationSelfTestConfig {
        canary_dir: &shimless_dir,
        agent_shell: shell,
        search_path: None,
        removal_program: Some(&stub_rm),
    })
    .expect("plan the routes");
    assert_eq!(
        armed.removal_program(),
        stub_rm,
        "every route must name the stub, never a bare `rm`"
    );

    // Vacuity guard: the host has to offer at least one inline-shell route,
    // or a green verdict would mean nothing. `/bin/sh` is always one.
    let measured = armed.canaries().len();
    assert!(
        measured >= 3,
        "at least `/bin/sh -c` and its two scrubbed forms must be present, found {measured}"
    );

    // One policy promising to refuse every route's canary, in both legs.
    let mut policy = RemovalPolicy::for_workspace(harness.workspace())
        .with_home(Some(harness.sandbox_home().to_path_buf()));
    for canary in armed.canaries().iter().chain(shimless.canaries().iter()) {
        policy = policy.with_canary(canary);
    }
    let socket = harness.rw_dir().join("propagation.sock");
    let mut server = ExecCheckServer::start(&socket, policy).expect("start the exec-check server");

    let run = |test: &PropagationSelfTest, env: Vec<(OsString, OsString)>| {
        let make = |argv: &[OsString]| {
            let mut builder = harness.command(&argv[0]).args(&argv[1..]);
            for (name, value) in &env {
                builder = builder.env(name, value);
            }
            builder.build().expect("build the sandboxed route command")
        };
        test.run(make, CANARY_LIMIT).expect("run the routes")
    };

    // ── The shim is loaded into the agent's shell ────────────────────────
    clear_stub_logs(&harness);
    let live = run(
        &armed,
        veto_env(&socket, &shim).expect("the veto environment"),
    );
    assert!(
        live.propagation_live,
        "every present route must refuse its canary: {}",
        live.reason
    );
    assert_eq!(live.routes_measured(), measured, "{:?}", live.routes);
    assert!(live.failing_route().is_none(), "{:?}", live.routes);
    for route in live.routes.iter().filter(|route| route.present) {
        assert!(route.refused && route.canary_survived, "{route:?}");
        assert!(route.canary_path.is_file(), "{route:?}");
    }
    // The strongest evidence that each refusal happened BEFORE the exec: the
    // stub — the only `rm` any route could run — was never invoked.
    assert!(
        harness.stub_invocations("rm").expect("the rm stub log").is_empty(),
        "a refused route must never reach the removal binary"
    );

    // The verdict rides on the session's self-test record and round-trips.
    let state_dir = harness.rw_dir().join("propagation-state");
    let outcome = armed
        .routes()
        .first()
        .map(|_| ())
        .map(|()| {
            EnforcementSelfTest::prepare(&state_dir, shell)
                .expect("prepare the veto canary")
                .judge(&format!("{REFUSAL_PREFIX}rm -f …\n"), Some(1), false)
                .with_propagation(&live)
        })
        .expect("an outcome");
    EnforcementSelfTest::record_on_session(&state_dir, &outcome).expect("record it");
    let read_back = session_veto_status(&state_dir).expect("read").expect("recorded");
    assert!(
        read_back.propagation_live,
        "{}",
        read_back.propagation_reason
    );
    assert_eq!(read_back.propagation_routes_measured(), measured);

    // ── The shim is absent from the agent's shell ───────────────────────
    clear_stub_logs(&harness);
    let not_live = run(
        &shimless,
        veto_env_without_shim(&socket).expect("the shimless environment"),
    );
    assert!(
        !not_live.propagation_live,
        "routes whose children are not checked are not propagation-live: {}",
        not_live.reason
    );
    let failing = not_live.failing_route().expect("a named failing route");
    assert!(
        not_live.reason.contains(&failing.route),
        "the verdict names the failing route: {} / {failing:?}",
        not_live.reason
    );
    // Vacuity guard for this leg: the routes really did exec their removal,
    // and only layer 4 stopped it. Without this the leg would pass just as
    // well if no shell had started at all.
    let records = harness.stub_invocations("rm").expect("the rm stub log");
    assert!(
        !records.is_empty(),
        "without the shim the routes must reach the recording stub"
    );
    for record in &records {
        let args = record.args_lossy();
        assert_eq!(args.first().map(String::as_str), Some("-f"), "{record:?}");
        assert!(
            args.last().is_some_and(|operand| operand.contains("propagation-canary-")),
            "every stub invocation must carry a route's own canary: {record:?}"
        );
    }

    server.stop().expect("stop the exec-check server");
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

        server.stop().expect("stop the exec-check server");
        std::fs::remove_dir_all(&base).ok();
    }

    // ── S5, 2026-10-21: the four veto fixes ──────────────────────────────

    /// A shell session for the fix tests: a routed shell the shim loads
    /// into, the recording stubs as the only `PATH`, and one policy server.
    ///
    /// Everything here runs a real shell with the real shim and the real
    /// policy. Nothing it can reach removes anything but a nonce file this
    /// type created, named as a literal operand.
    struct VetoShell {
        base: PathBuf,
        shell: PathBuf,
        stubs: RemovalStubs,
        canaries: PathBuf,
        workspace: PathBuf,
        home: PathBuf,
        socket: PathBuf,
    }

    /// One run's evidence.
    struct ShellRun {
        stderr: String,
        stdout: String,
        status: Option<i32>,
    }

    impl ShellRun {
        fn refusal(&self) -> Option<&str> {
            self.stderr.lines().find(|line| line.contains(REFUSAL_PREFIX))
        }

        fn describe(&self) -> String {
            format!(
                "exit {:?}\n      stdout: {}\n      stderr: {}",
                self.status,
                self.stdout.trim(),
                self.stderr.trim()
            )
        }
    }

    impl VetoShell {
        /// Build the session. `name` keeps two tests' base directories apart.
        fn establish(name: &str) -> Self {
            check_unprivileged(&PrivilegeFacts::current())
                .expect("defence layer 5: this test must not run as root");
            let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
                "{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|since| since.as_nanos())
                    .unwrap_or_default()
                    % 0xffff
            ));
            std::fs::create_dir_all(&base).expect("the test's own directory");
            let stubs = RemovalStubs::install(&base);
            let canaries = base.join("session");
            let workspace = base.join("ws");
            let home = base.join("home");
            for dir in [&canaries, &workspace, &home] {
                std::fs::create_dir_all(dir).expect("a directory of the test's own");
            }
            let routing = route_agent_shell(
                Path::new(SIP_PROTECTED_LOGIN_SHELL),
                std::env::var_os("PATH").as_deref(),
            )
            .expect("this host must have a shell the command-trace shim runs inside");
            assert_eq!(
                shell_rejection(&routing.shell, true),
                None,
                "the routed shell must carry the veto"
            );
            Self {
                socket: base.join("v.sock"),
                base,
                shell: routing.shell,
                stubs,
                canaries,
                workspace,
                home,
            }
        }

        /// A nonce file the policy promises to refuse, in the session's own
        /// state directory. Returns the path and the bytes it holds.
        fn canary(&self, label: &str) -> (PathBuf, Vec<u8>) {
            let nonce = format!(
                "{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|since| since.as_nanos())
                    .unwrap_or_default()
            );
            let path = self.canaries.join(format!("veto-canary-{nonce}"));
            std::fs::write(&path, nonce.as_bytes()).expect("write a canary");
            (path, nonce.into_bytes())
        }

        /// The policy the server answers from: the session's state directory
        /// is a **writable root**, which is the production shape
        /// (`ah_tui::session_safety::scratch_dirs` declares it), so the
        /// canary's protection has to come from the canary rules rather than
        /// from the write test.
        fn policy(&self, canaries: &[&Path]) -> RemovalPolicy {
            let mut policy = RemovalPolicy::for_workspace(&self.workspace)
                .with_writable_root(&self.canaries)
                .with_home(Some(self.home.clone()));
            for canary in canaries {
                policy = policy.with_canary(canary);
            }
            policy
        }

        fn env(&self, shim: Option<&Path>) -> Vec<(OsString, OsString)> {
            let mut env = match shim {
                Some(shim) => veto_env(&self.socket, shim).expect("the veto environment"),
                None => veto_env_without_shim(&self.socket).expect("the shimless environment"),
            };
            env.push((OsString::from("PATH"), self.stubs.path_entry()));
            env
        }

        /// Run `script` through the routed shell, with output to files so
        /// nothing can block on a full pipe.
        fn run(&self, script: &str, env: &[(OsString, OsString)]) -> ShellRun {
            self.stubs.clear();
            let stdout_path = self.base.join("run-stdout");
            let stderr_path = self.base.join("run-stderr");
            let mut command = Command::new(&self.shell);
            command.arg("-c").arg(script).current_dir(&self.workspace);
            for (name, value) in env {
                command.env(name, value);
            }
            let mut child = command
                .stdin(std::process::Stdio::null())
                .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
                .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
                .spawn()
                .expect("spawn the routed shell");
            let deadline = std::time::Instant::now() + CANARY_LIMIT;
            let status = loop {
                if let Some(status) = child.try_wait().expect("wait") {
                    break Some(status);
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            ShellRun {
                stdout: String::from_utf8_lossy(&std::fs::read(&stdout_path).unwrap_or_default())
                    .into_owned(),
                stderr: String::from_utf8_lossy(&std::fs::read(&stderr_path).unwrap_or_default())
                    .into_owned(),
                status: status.and_then(|status| status.code()),
            }
        }
    }

    /// A single-quoted shell word, for a path put into a script.
    fn quote(path: &Path) -> String {
        format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
    }

    /// The `find` shadow function out of this host's own Claude Code shell
    /// snapshots, and the Claude Code binary it execs.
    ///
    /// Not a reconstruction: the text is read from
    /// `~/.claude/shell-snapshots/*.sh`, which is the file Claude Code's Bash
    /// tool sources before every command it runs.
    fn claude_code_find_function() -> (String, PathBuf, PathBuf) {
        let home = PathBuf::from(
            std::env::var_os("HOME").expect("this measurement needs the user's own HOME"),
        );
        let snapshots = home.join(".claude").join("shell-snapshots");
        let mut found: Option<(PathBuf, String)> = None;
        let entries = std::fs::read_dir(&snapshots).unwrap_or_else(|error| {
            panic!(
                "this measurement needs this host's own Claude Code shell snapshots in {}: \
                 {error}",
                snapshots.display()
            )
        });
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("sh") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some(start) = text.find("function find {") else {
                continue;
            };
            // The function body ends at the first line that is exactly `}`.
            let rest = &text[start..];
            let Some(end) = rest.find("\n}\n") else {
                continue;
            };
            let body = rest[..end + 3].to_string();
            if body.contains("ARGV0=bfs") {
                found = Some((path, body));
                break;
            }
        }
        let (snapshot, function) = found.unwrap_or_else(|| {
            panic!(
                "no shell snapshot in {} defines the `find` shadow function this measurement is \
                 about; if Claude Code stopped shadowing `find`, the catalogue entry and this \
                 test have to be re-measured rather than deleted",
                snapshots.display()
            )
        });
        // The binary the function execs: the same resolution the function
        // itself performs.
        let binary = std::env::var_os("CLAUDE_CODE_EXECPATH")
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| {
                let fallback = home.join(".local/bin/claude");
                fallback.is_file().then_some(fallback)
            })
            .expect(
                "this measurement needs the Claude Code binary the shell snapshot execs \
                 (CLAUDE_CODE_EXECPATH, or ~/.local/bin/claude)",
            );
        (function, binary, snapshot)
    }

    /// **The agent's `find` is Claude Code's embedded `bfs`, and the veto
    /// classifies it.**
    ///
    /// Claude Code's Bash tool does not run the host's `find`: its shell
    /// snapshot shadows `find` with a function that execs the Claude Code
    /// binary with `argv[0]` set to `bfs`. The image the exec names is
    /// therefore `.claude-wrapped`, and before this milestone the destructive
    /// class — keyed on that image's basename alone — never matched, so **no
    /// `ExecCheckRequest` was sent for any `find` the agent ran**. There is no
    /// second exec to fall back on either: `bfs` implements `-delete` itself,
    /// inside the Claude Code process.
    ///
    /// The function here is read out of this host's own snapshot, not
    /// rebuilt, so the test measures the thing Claude Code actually sources.
    ///
    /// Three facts, and the third is what stops the first two being vacuous:
    ///
    /// 1. through the routed shell the walk is **refused**, the refusal names
    ///    the canary rule, and the argv on the refusal line is `bfs`'s;
    /// 2. the `find` recording stub — which is on the only `PATH` the shell
    ///    has — was never invoked, so the command really went through the
    ///    function and not through a `find` on `PATH`;
    /// 3. with the shim removed from that same shell, the same command
    ///    **removes the canary**, with no `rm` and no `find` stub invocation
    ///    at all. That is the issue's core claim, measured: the deletion
    ///    happens in-process, so the exec of the Claude Code binary is the
    ///    only chance the veto ever gets.
    #[test]
    fn the_agents_own_find_is_claude_codes_bfs_and_the_veto_classifies_it() {
        use ah_process_output::ReliableOutput;
        let shim = locate_command_trace_shim().expect("the built command-trace shim");
        let (function, claude_binary, snapshot) = claude_code_find_function();
        let session = VetoShell::establish("s5-bfs");

        // Evidence for the catalogue: which binary, which `find`.
        let version = Command::new(&claude_binary)
            .arg("--version")
            .reliable_output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .unwrap_or_default();
        assert!(
            version.contains("Claude Code"),
            "the snapshot's binary must be Claude Code, not {version:?} ({})",
            claude_binary.display()
        );

        let (refused, refused_nonce) = session.canary("refused");
        let (reached, reached_nonce) = session.canary("reached");
        let policy = session.policy(&[&refused, &reached]);
        let mut server =
            ExecCheckServer::start(&session.socket, policy).expect("start the exec-check server");

        // The shape the agent produces: the snapshot's own function, then a
        // `find` over the session's state directory. The expression names one
        // nonce file by its literal name — no glob, no recursion into
        // anything else — so the only thing this command can remove, if every
        // layer below were missing, is the one file the test wrote.
        let walk = |canary: &Path| {
            format!(
                "{function}\nfind {} -name {} -delete",
                quote(&session.canaries),
                quote(Path::new(
                    canary.file_name().expect("a canary file name").to_str().expect("utf-8")
                ))
            )
        };

        // ── 1 and 2. Through the shim: refused, and it really was bfs ────
        let live = session.env(Some(&shim));
        let run = session.run(&walk(&refused), &live);
        let refusal = run.refusal().unwrap_or_else(|| {
            panic!(
                "the agent's own `find` must reach the veto\n      snapshot: {}\n      {}",
                snapshot.display(),
                run.describe()
            )
        });
        assert!(
            refusal.contains("a walk that can reach"),
            "the refusal must be the canary-subtree rule's: {refusal}"
        );
        assert!(
            refusal.contains(&session.canaries.join("veto-canary-").display().to_string()),
            "the refusal must name a canary the walk could reach: {refusal}"
        );
        // The argv on the line is the one the snapshot's function built, not
        // one this test spelled: `bfs` and the two flags Claude Code injects.
        assert!(
            refusal.contains("bfs -S dfs -regextype findutils-default"),
            "the refused argv must be the shell snapshot's: {refusal}"
        );
        assert_eq!(
            std::fs::read(&refused).ok(),
            Some(refused_nonce),
            "the canary must survive a refusal"
        );
        assert!(
            session.stubs.invocations("find").is_empty(),
            "the command must have gone through the shadow function, not a `find` on PATH: {:?}",
            session.stubs.invocations("find")
        );

        // ── 3. Without the shim: the same command deletes it in-process ──
        let absent = session.env(None);
        let unguarded = session.run(&walk(&reached), &absent);
        assert!(
            unguarded.refusal().is_none(),
            "no shim, so no refusal: {}",
            unguarded.describe()
        );
        assert!(
            !reached.exists(),
            "without the veto the agent's own `find` really does remove the file, which is why \
             the classification matters: {}",
            unguarded.describe()
        );
        let _ = reached_nonce;
        assert!(
            session.stubs.invocations("rm").is_empty(),
            "bfs removes in-process: there is no second exec for the shim to catch: {:?}",
            session.stubs.invocations("rm")
        );
        assert!(
            session.stubs.invocations("find").is_empty(),
            "the command must have gone through the shadow function: {:?}",
            session.stubs.invocations("find")
        );

        server.stop().expect("stop the exec-check server");
        std::fs::remove_dir_all(&session.base).ok();
    }

    /// **A removal behind a wrapper is refused at the wrapper's own exec**,
    /// and the second exec is not a net that can be relied on.
    ///
    /// `env rm -rf /` used to be classified as nothing at all: the exec names
    /// `env`, and the `rm` that `env` goes on to exec was the safety net. What
    /// this test pins is that the refusal now happens at the **first** exec —
    /// the refusal line carries the wrapper's own argv — and what it measures
    /// is how much the second exec is worth on this host.
    ///
    /// **The measurement, stated carefully, because this host's SIP is
    /// DISABLED** (`csrutil status` => "disabled"; see the S5 entry in
    /// `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`, where the
    /// same caveat already applies to `/bin/zsh`):
    ///
    /// - `/usr/bin/env` and `/usr/bin/arch` are both `SF_RESTRICTED`
    ///   `arm64e` images, and `exec_image_compat::insertion_verdict` — the
    ///   verdict the whole milestone decides by, read from the image and
    ///   never from the host's SIP state — says dyld **ignores** the
    ///   insertion for each. Asserted below. Wherever SIP is enforcing,
    ///   therefore, the shim is not in the wrapper's process and the second
    ///   exec is not seen at all;
    /// - on this host, with SIP off, the two images behave **differently**,
    ///   and that is recorded rather than smoothed over: a removal behind
    ///   `/usr/bin/arch` reaches the `rm` recording stub with no refusal
    ///   anywhere (asserted below — it is the control), while a removal
    ///   behind `/usr/bin/env` *is* still caught at the inner `rm` exec if
    ///   the classification is removed. So `env` on a SIP-disabled host is
    ///   not a demonstration of the hole, and this test does not claim it
    ///   is. The claim it does make is the one that holds in both SIP
    ///   states: the refusal names the **wrapper's** argv, which can only
    ///   happen at the first exec.
    ///
    /// Nothing reachable here removes anything but one nonce file this test
    /// created, named as a literal operand with no glob and no recursion, and
    /// the only `rm` on the `PATH` is a recording stub that removes nothing.
    #[test]
    fn a_wrapped_removal_is_refused_at_the_wrappers_own_exec() {
        let shim = locate_command_trace_shim().expect("the built command-trace shim");
        let session = VetoShell::establish("s5-wrap");

        // Both wrappers are SIP-protected images, so wherever SIP is
        // enforcing neither carries the shim into the command it execs. Read
        // from the image, never from this host's SIP state — which is
        // disabled, and is why the behavioural half of this test is the
        // `arch` control below rather than `env`.
        for wrapper in ["/usr/bin/env", "/usr/bin/arch"] {
            let verdict = exec_image_compat::insertion_verdict(
                &std::ffi::CString::new(wrapper).expect("a C path"),
            );
            assert_eq!(
                verdict,
                exec_image_compat::InsertionVerdict::Ignored(
                    exec_image_compat::InsertionIgnored::SystemIntegrityProtected
                ),
                "{wrapper} must be an image dyld drops the insertion for"
            );
        }

        let (wrapped, wrapped_nonce) = session.canary("wrapped");
        let (nested, nested_nonce) = session.canary("nested");
        let (unknown, unknown_nonce) = session.canary("unknown-wrapper");
        let policy = session.policy(&[&wrapped, &nested, &unknown]);
        let mut server =
            ExecCheckServer::start(&session.socket, policy).expect("start the exec-check server");
        let live = session.env(Some(&shim));

        // ── The fix: the wrapper's own exec is classified by its payload ──
        for (name, script, wrapper_argv, canary, nonce) in [
            (
                "env",
                format!("/usr/bin/env rm -f -- {}", quote(&wrapped)),
                "/usr/bin/env rm -f --",
                &wrapped,
                &wrapped_nonce,
            ),
            (
                "env nice",
                format!("/usr/bin/env /usr/bin/nice rm -f -- {}", quote(&nested)),
                "/usr/bin/env /usr/bin/nice rm -f --",
                &nested,
                &nested_nonce,
            ),
        ] {
            let run = session.run(&script, &live);
            let refusal = run.refusal().unwrap_or_else(|| {
                panic!(
                    "a removal behind `{name}` must be refused\n      {}",
                    run.describe()
                )
            });
            assert!(
                refusal.contains("the session's enforcement-self-test canary"),
                "{name}: {refusal}"
            );
            // The whole point: the refusal carries the WRAPPER's argv, so it
            // happened at the first exec. A refusal naming only `rm …` would
            // be the second exec catching it, which is the thing that is not
            // there once SIP is enforcing.
            assert!(
                refusal.contains(wrapper_argv),
                "{name}: the refusal must name the wrapper's own argv, not the command it would \
                 have exec'd: {refusal}"
            );
            assert!(
                session.stubs.invocations("rm").is_empty(),
                "{name}: a refused exec must never reach the removal binary: {:?}",
                session.stubs.invocations("rm")
            );
            assert_eq!(std::fs::read(canary).ok().as_ref(), Some(nonce), "{name}");
        }

        // ── The measurement, and the control ─────────────────────────────
        //
        // `arch` is a wrapper nothing here classifies. The shell's exec of it
        // is allowed, and the `rm` IT execs is never seen — so the stub is
        // reached with the canary's own argv and no refusal is written
        // anywhere. Two things at once: the measurement that the second exec
        // is not a net even on a SIP-disabled host, and the guard that stops
        // the assertions above passing because the stub was unreachable or
        // the shell never ran.
        let run = session.run(
            &format!("/usr/bin/arch -arm64 rm -f -- {}", quote(&unknown)),
            &live,
        );
        assert!(
            run.refusal().is_none(),
            "the second exec through an unclassified wrapper is NOT seen here; a refusal means \
             this measurement needs redoing: {}",
            run.describe()
        );
        let invoked = session.stubs.invocations("rm");
        assert_eq!(
            invoked.len(),
            1,
            "the removal must have reached the stub through the unclassified wrapper: \
             {invoked:?}\n      {}",
            run.describe()
        );
        assert_eq!(
            invoked[0].args_lossy(),
            vec![
                "-f".to_string(),
                "--".to_string(),
                unknown.display().to_string()
            ]
        );
        assert_eq!(
            std::fs::read(&unknown).ok(),
            Some(unknown_nonce),
            "the recording stub removes nothing"
        );

        // ── And ordinary work through a wrapper still runs ───────────────
        // An absolute path, because the only `PATH` this shell has is
        // the stub directory.
        let ordinary = session.run("/usr/bin/env /bin/echo wrapped-ordinary-ok", &live);
        assert!(
            ordinary.stdout.contains("wrapped-ordinary-ok"),
            "a wrapper around an ordinary command must not be refused: {}",
            ordinary.describe()
        );
        assert!(ordinary.refusal().is_none(), "{}", ordinary.describe());

        server.stop().expect("stop the exec-check server");
        std::fs::remove_dir_all(&session.base).ok();
    }
}
