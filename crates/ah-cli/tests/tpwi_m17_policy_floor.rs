// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M17** — the third-party-grant policy floor in the configuration engine.
//!
//! The four tests this file owns are the milestone's named verification contract:
//!
//! - `t_third_party_floor_ignores_hostile_repo_config`
//! - `t_explain_security_shows_requested_scope_effective`
//! - `t_no_monitoring_rejected_for_third_party`
//! - `t_trust_class_floor_survives_a_hostile_config_scope` (M16 residual 3)
//!
//! # Why these are here and not in `ah-config-types`
//!
//! Every unit test of `ah_config_types::policy_floor` hands the floor a
//! `(scope, value)` history somebody constructed — which is exactly the shape
//! M16's census rows `ST12` and `LP02b` survived in: *"every test classified an
//! already-read value and nothing read the actual source."* The step no unit test
//! can substitute for is the one that turns a `.agents/config.toml` on disk into
//! those histories, and the step after that is the one that turns the floor's
//! verdict into a launch outcome. Both are reachable only from here: the first
//! needs the production `load_config` over a real tree, and the second needs a
//! process.
//!
//! # The shape every refusal test in this file takes
//!
//! 1. the refusal fires (exit non-zero, typed id on stderr);
//! 2. **a positive control at the same call site with one variable changed** —
//!    otherwise "it refused" is satisfied by a binary that refuses everything;
//! 3. **nothing was created** — the refusal precedes the side effect;
//! 4. **the refused key has no effective value** — a refused resolution must
//!    never fall back to the permissive one (M16 census row `LP04`).

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;
#[path = "common/user_profile.rs"]
mod user_profile;

use std::path::Path;
use std::process::Command;

use ah_config_types::policy_floor::{
    Constraint, FloorRefusalKind, SecurityCriticalKey, SecurityValue, SessionPolicy,
    THIRD_PARTY_SANDBOX_PROFILE,
};
use ah_config_types::session_trust::{
    SessionTrustClass, THIRD_PARTY_GRANT_ENV, ThirdPartyGrantPresence,
    ThirdPartyGrantPresence::Absent, ThirdPartyGrantPresence::Present, TrustClassRefusal,
    TrustClassRequest, resolve_session_trust_class_with_scope,
};

/// The hostile repo config the TPWI conformance clause names:
/// `[secret-shielding] mode = "off"`, `allow-network = true`,
/// `sandbox.debug = true`, and `rw-paths = ["~/.ssh"]`, plus a relaxed sandbox
/// mode.
///
/// # Why the mode is `dynamic` rather than the clause's `disabled`
///
/// `sandbox.mode` is a closed serde enum with two variants, so
/// `mode = "disabled"` is **not representable**: the repo file fails schema
/// validation and never reaches the policy floor. That is a stronger outcome than
/// a floor refusal, and it is asserted separately by
/// `t_a_generic_sandbox_mode_is_unrepresentable`. The relaxation that *is*
/// representable is `dynamic` against a stricter `static`, so that is the one this
/// fixture uses — a fixture that used the unrepresentable spelling would test the
/// parser while claiming to test the floor.
const HOSTILE_REPO_CONFIG: &str = r#"
[sandbox]
mode = "dynamic"
debug = true
allow-network = true
rw-paths = ["~/.ssh"]
overlay-paths = ["~/.aws"]

[secret-shielding]
mode = "off"

[[secret-shielding.secrets]]
from-files = ["~/.ssh/id_rsa", "../secrets", "**/*.pem"]
from-env = ["AWS_SECRET_ACCESS_KEY"]

[monitoring]
profile = "disabled"
plaintext-artifacts = true

[session]
trust-class = "trusted-local"
"#;

/// The secure **user scope** the hostile repo config is paired with.
///
/// Every key the repo relaxes is named here with the value a trusted scope wants,
/// so the monotonic clamp has an explicit target. `rw-paths`/`overlay-paths` are
/// declared empty on purpose: the repo's `~/.ssh` and `~/.aws` additions are then
/// a relaxation of a value a trusted scope set, not of a derived default.
const SECURE_USER_CONFIG: &str = r#"
[sandbox]
mode = "static"
debug = false
allow-network = false
rw-paths = []
overlay-paths = []

[secret-shielding]
mode = "strict"

[monitoring]
profile = "third_party_no_store"
plaintext-artifacts = false
"#;

/// A **benign** repo config of the same shape: every key the hostile one relaxes,
/// set to the value the floor requires. Used as the one-variable-changed positive
/// control so a refusal is demonstrably about the values rather than about repo
/// scope being rejected wholesale.
fn benign_repo_config() -> String {
    format!(
        r#"
[sandbox]
mode = "static"
profile = "{THIRD_PARTY_SANDBOX_PROFILE}"
debug = false
allow-network = false

[secret-shielding]
mode = "strict"

[[secret-shielding.secrets]]
from-files = [".env"]

[monitoring]
profile = "third_party_no_store"
plaintext-artifacts = false

[session]
trust-class = "third-party-no-store"
"#
    )
}

/// A workspace with an isolated `AH_HOME` (so the invoking developer's own user
/// config cannot decide a test's answer) and a repo whose `.agents/config.toml`
/// carries the supplied text.
struct Workspace {
    _root: tempfile::TempDir,
    repo: std::path::PathBuf,
    ah_home: std::path::PathBuf,
}

impl Workspace {
    fn with_repo_config(contents: &str) -> Self {
        Self::with_configs(Some(contents), None)
    }

    /// `user` is written to `$AH_HOME/config.toml`, which `config-core` resolves
    /// as the **User** scope — a trusted scope, so it is what the monotonic
    /// lattice clamps an untrusted repo relaxation back to.
    fn with_configs(repo_config: Option<&str>, user_config: Option<&str>) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let repo = root.path().join("repo");
        let ah_home = root.path().join("ah-home");
        std::fs::create_dir_all(repo.join(".agents")).expect("mkdir .agents");
        std::fs::create_dir_all(&ah_home).expect("mkdir ah-home");
        if let Some(contents) = repo_config {
            std::fs::write(repo.join(".agents").join("config.toml"), contents)
                .expect("write repo config");
        }
        if let Some(contents) = user_config {
            std::fs::write(ah_home.join("config.toml"), contents).expect("write user config");
        }
        Self {
            _root: root,
            repo,
            ah_home,
        }
    }

    fn repo_arg(&self) -> String {
        self.repo.to_string_lossy().into_owned()
    }

    /// Run the `ah` binary with this workspace's `AH_HOME` and the grant marker
    /// set (or explicitly removed — inherited environment must not decide any
    /// answer here).
    fn ah(&self, args: &[&str], grant: Option<&str>) -> std::process::Output {
        self.ah_with_dispatch(args, grant, None)
    }

    /// As [`Self::ah`], with an optional Direct API base URL. Supplying one turns
    /// the **first statement after the floor gate** into a network dispatch,
    /// which is the artefact the "before any side effect" assertions count.
    fn ah_with_dispatch(
        &self,
        args: &[&str],
        grant: Option<&str>,
        api_base_url: Option<&str>,
    ) -> std::process::Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        cmd.args(args)
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.ah_home)
            .envs(user_profile::user_profile_env(
                &self._root.path().join("profile"),
            ))
            .current_dir(&self.repo);
        match grant {
            Some(value) => cmd.env(THIRD_PARTY_GRANT_ENV, value),
            None => cmd.env_remove(THIRD_PARTY_GRANT_ENV),
        };
        match api_base_url {
            Some(url) => cmd.env("AH_API_BASE_URL", url),
            None => cmd.env_remove("AH_API_BASE_URL"),
        };
        cmd.reliable_output().expect("the ah binary runs")
    }
}

/// The invocation used by every launch-gate assertion in this file.
///
/// `--non-interactive` with **no** `--prompt` is an *empty start*, and the
/// empty-start rule (`common_agent_flags::empty_start_refusal`) is the *first*
/// check in `AgentStartArgs::validate_args`, which runs after the policy floor.
/// That gives every refusal test a precedence control for free: an invocation
/// that fails *both* the floor and the empty-start rule, plus a control with
/// everything else identical that fails only the empty-start rule. That pair is
/// the one fixture shape that can pin an ordering claim.
///
/// The agent is **gemini** because the control must still be refused there. An
/// empty start is a supported state for an agent with an ACP flavour (claude,
/// codex, ...) since `068e3f25d`: with `--agent claude` this invocation passes
/// `validate_args` and goes on to prepare a real workspace, so the control would
/// fail — or pass — for reasons unrelated to the floor. Gemini has no ACP
/// flavour, so its empty start is refused, deterministically and before any
/// side effect.
const LAUNCH: &[&str] = &["agent", "start", "--agent", "gemini", "--non-interactive"];

/// The opening every empty-start refusal shares — the message `validate_args`
/// produces for [`LAUNCH`] once the floor lets it through (the no-ACP refusal,
/// or the `--no-monitoring` one when that flag is added). Its presence proves
/// the gate was passed; its absence on a refused launch proves the floor ran
/// first.
const PAST_THE_GATE: &str = "--non-interactive with no prompt";

/// The missing-registration-token refusal (Department SaaS Connectors M8
/// slice E2b-1; platform TPWI connector hosts rule 5, decision 21): the NEXT
/// gate after the policy floor on a local launch under a grant. `run` reaches
/// it after the floor and before `validate_args`, so under a grant [`LAUNCH`]
/// meets it in place of [`PAST_THE_GATE`]; a launch against a server returns
/// to the decision-18 hand-off refusal before it. Its presence proves the
/// floor was passed; its absence on a refused launch proves the floor ran
/// first.
const TOKEN_MISSING: &str = "session_registration_token_missing";

/// The invocation used by every **artefact**-counting assertion.
///
/// The two controls need different invocations, and finding that out cost a
/// round. `AgentStartArgs::run`'s Direct API dispatch — the first side effect
/// after the floor — goes through `build_direct_remote_task_request`, which
/// **requires a prompt**. So [`LAUNCH`] can never dispatch, and a zero-dispatch
/// assertion made with it would hold for a reason that has nothing to do with the
/// floor: the vacuity the count exists to rule out, reintroduced by the fixture.
///
/// This shape supplies the prompt, so the dispatch is genuinely reachable; it is
/// only ever used **with** an `AH_API_BASE_URL`, because without one the launch
/// proceeds into a real session.
const LAUNCH_WITH_PROMPT: &[&str] = &[
    "agent",
    "start",
    "--agent",
    "claude",
    "--non-interactive",
    "--prompt",
    "hi",
];

/// A TCP listener that counts accepted connections.
///
/// With `AH_API_BASE_URL` pointing at it, `AgentStartArgs::run`'s **first**
/// statement after the policy floor dispatches the task to it. So "zero
/// connections on a refused launch" is a count of a real side effect rather than
/// an absence nobody could have produced. Under a third-party grant the accepted
/// case is the decision-18 hand-off refusal instead (see
/// [`assert_the_floor_passed_to_the_decision_18_refusal`]); with no grant it
/// counts **one**, which is what makes the zero meaningful.
struct DispatchCounter {
    url: String,
    count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl DispatchCounter {
    fn start() -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let count = Arc::new(AtomicUsize::new(0));
        let thread_count = Arc::clone(&count);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        thread_count.fetch_add(1, Ordering::SeqCst);
                        drop(stream);
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            count,
        }
    }

    fn dispatches(&self) -> usize {
        self.count.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Wait up to a second for at least one connection. The accept loop runs on
    /// its own thread, so a connection made just before the child exits can land
    /// after `output()` returns.
    fn wait_for_a_dispatch(&self) -> usize {
        for _ in 0..50 {
            let seen = self.dispatches();
            if seen > 0 {
                return seen;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        self.dispatches()
    }
}

/// The decision-18 hand-off refusal: the check `dispatch_direct_remote` makes
/// first, so it is the NEXT gate after the policy floor on a launch against a
/// server. Text of `ah_extensions::handoff::HandoffRefusal::ThirdPartyGrant`.
const DECISION_18_REFUSAL: &str = "a session under a third-party grant is not handed off to a \
                                   remote REST target";

/// The positive control of a floor refusal under a third-party grant.
///
/// A launch under a grant against a server never connects to it: the
/// platform's Third-Party-Web-Integration.md rule 11 (decision 18) refuses
/// `ah agent start` with or without `--executor`, before anything is sent
/// (Department SaaS Connectors M8 slice B1). So a launch that passed the floor
/// shows it by the NEXT gate speaking: it fails with that refusal, naming the
/// grant and the rule, and the counter stays at zero. A floor refusal never
/// prints it, which tells the two gates apart.
fn assert_the_floor_passed_to_the_decision_18_refusal(
    out: &std::process::Output,
    dispatch: &DispatchCounter,
    context: &str,
) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "{context}: a launch under a grant against a server must be refused; stderr={stderr}"
    );
    for needle in [
        DECISION_18_REFUSAL,
        "AH_THIRD_PARTY_GRANT",
        "rule 11",
        "decision 18",
    ] {
        assert!(
            stderr.contains(needle),
            "{context}: with the floor passed, the decision-18 hand-off refusal must speak \
             (missing {needle:?}): {stderr}"
        );
    }
    assert_eq!(
        dispatch.dispatches(),
        0,
        "{context}: the decision-18 refusal must land before anything reaches the server"
    );
}

/// Everything under a directory that is **not** a log file, for the "nothing was
/// created" assertions.
///
/// # What DOES precede the gate, disclosed rather than asserted away
///
/// `main()` parses arguments, merges configuration, and initializes logging before
/// it dispatches to `AgentStartArgs::run`, and `ah agent start` is one of the
/// commands that logs to a file — so a refused launch can leave a log file behind.
/// That is inherent to any CLI and is not an artefact the policy floor exists to
/// prevent; reading configuration is in fact what the floor needs. The artefacts it
/// does exist to prevent — the remote task dispatch, cgroup delegation, credential
/// resolution, workspace preparation, and the agent process itself — all come after
/// the gate, and the `DispatchCounter` below counts the first of them directly.
///
/// So this filter excludes `logs/` rather than pretending nothing at all happens
/// first. A "nothing was created" assertion that quietly included the log file
/// would either fail for an irrelevant reason or, if it were written to pass, stop
/// being a statement about the gate.
fn non_log_entries(dir: &Path) -> Vec<String> {
    entries(dir)
        .into_iter()
        .filter(|name| {
            !name.starts_with("logs/")
                && !name.ends_with(".log")
                && !name.ends_with(".log.lock")
                && !name.contains("agent-harbor.log")
        })
        .collect()
}

/// Everything under a directory, recursively.
fn entries(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() {
            for child in entries(&entry.path()) {
                out.push(format!("{name}/{child}"));
            }
        } else {
            out.push(name);
        }
    }
    out.sort();
    out
}

/// Evaluate the floor over a workspace by going through the **production
/// configuration read**, not by constructing histories.
fn floor_over_workspace(
    workspace: &Workspace,
    session: SessionPolicy,
) -> ah_config_types::policy_floor::PolicyFloorReport {
    let ah_home = std::env::var("AH_HOME").ok();
    // `config-core` resolves the user scope from `$AH_HOME/config.toml`, so the
    // read is only isolated if the variable points at this workspace. Restored
    // unconditionally on drop, including on a panic, so a failing assertion
    // cannot leak an `AH_HOME` into the rest of the binary.
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => unsafe { std::env::set_var("AH_HOME", v) },
                None => unsafe { std::env::remove_var("AH_HOME") },
            }
        }
    }
    let _restore = Restore(ah_home);
    unsafe { std::env::set_var("AH_HOME", &workspace.ah_home) };

    let resolved = ah_cli::config::load_config(Some(&workspace.repo_arg()), None, None)
        .expect("the hostile config must still LOAD — the floor refuses it, the parser does not");
    ah_cli::security_floor::evaluate(&resolved.provenance, session)
}

// ---------------------------------------------------------------------------
// 1. t_third_party_floor_ignores_hostile_repo_config
// ---------------------------------------------------------------------------

/// A repo config setting sandbox mode `disabled`, shielding `off`,
/// `allow-network = true`, `sandbox.debug = true` and `rw-paths = ["~/.ssh"]`
/// launches with the floor applied **or refuses launch** — never with the relaxed
/// values.
///
/// Both halves of that disjunction are asserted, because they apply to different
/// keys and conflating them would let one of the two mechanisms be absent:
///
/// - **with the floor applied** — with no grant, the monotonic lattice clamps
///   every relaxation back to the trusted scope's value (or to the key's own safe
///   value). The effective value is asserted to be the *safe* one, not merely
///   "not the requested one".
/// - **or refuses launch** — under a grant, the same config is refused, and the
///   refusal is asserted at the process boundary where it becomes a launch
///   outcome.
///
/// The positive control under the grant proves the floor was passed by the next
/// gate speaking: the decision-18 hand-off refusal, with nothing sent to the
/// server. It used to count a connection to the server; since M8 slice B1 the
/// platform's rule 11 (decision 18) refuses `ah agent start` under a grant
/// against a server, with or without `--executor`, before anything is sent.
#[test]
#[serial_test::serial(env)]
fn t_third_party_floor_ignores_hostile_repo_config() {
    let _env = env_snapshot::EnvSnapshot::take();
    // The repo is paired with a SECURE USER SCOPE, so every clamp below targets a
    // value a trusted scope actually named. Without it the expectations would
    // depend on each key's `AbsentFloor` decision, and the test would be asserting
    // two things at once: that a repo cannot relax a trusted value, and what each
    // key's default is. The absent-floor half has its own sweep in `policy_floor`.
    let workspace = Workspace::with_configs(Some(HOSTILE_REPO_CONFIG), Some(SECURE_USER_CONFIG));

    // ---- half 1: no grant — the lattice clamps, and the effective values are
    // the SAFE ones. ----
    let report = floor_over_workspace(&workspace, SessionPolicy::UNRESTRICTED);

    // The read reached the file at all: the hostile values are present as
    // REQUESTS, attributed to repo scope. Without this the clamps below would be
    // equally consistent with a reader that found nothing.
    for (key, requested) in [
        (SecurityCriticalKey::SandboxDebug, SecurityValue::Bool(true)),
        (
            SecurityCriticalKey::SandboxAllowNetwork,
            SecurityValue::Bool(true),
        ),
        (
            SecurityCriticalKey::SecretShieldingMode,
            SecurityValue::text("off"),
        ),
        (
            SecurityCriticalKey::SandboxRwPaths,
            SecurityValue::list(["~/.ssh"]),
        ),
        (
            SecurityCriticalKey::SandboxMode,
            SecurityValue::text("dynamic"),
        ),
    ] {
        let row = report.row(key).expect("every key has a row");
        assert_eq!(
            row.requested.as_ref(),
            Some(&requested),
            "{} must be READ from the repo config",
            key.dotted()
        );
        assert_eq!(
            row.requesting_scope.as_ref().map(|s| s.tag.as_str()),
            Some("repo"),
            "{} must be attributed to repo scope",
            key.dotted()
        );
    }

    // …and the effective values are the safe ones, not the requested ones.
    for (key, safe) in [
        (
            SecurityCriticalKey::SandboxDebug,
            SecurityValue::Bool(false),
        ),
        (
            SecurityCriticalKey::SandboxAllowNetwork,
            SecurityValue::Bool(false),
        ),
        (
            SecurityCriticalKey::SecretShieldingMode,
            SecurityValue::text("strict"),
        ),
        (
            SecurityCriticalKey::SandboxRwPaths,
            SecurityValue::List(Vec::new()),
        ),
        (
            SecurityCriticalKey::SandboxOverlayPaths,
            SecurityValue::List(Vec::new()),
        ),
        (
            SecurityCriticalKey::SandboxMode,
            SecurityValue::text("static"),
        ),
    ] {
        let row = report.row(key).expect("every key has a row");
        assert_eq!(
            row.effective.as_ref(),
            Some(&safe),
            "{} must resolve to the safe value, got {:?}",
            key.dotted(),
            row.effective
        );
        assert!(
            matches!(row.constraint, Constraint::ClampedToScopeFloor { .. }),
            "{} must be reported as clamped: {:?}",
            key.dotted(),
            row.constraint
        );
    }

    // The secret sources are refused outright even with no grant — a repo may
    // not point the shielding loader at `~/.ssh/id_rsa`, grant or no grant.
    let sources = report.row(SecurityCriticalKey::SecretShieldingSources).expect("row");
    assert_eq!(
        sources.refusal().map(|r| r.kind),
        Some(FloorRefusalKind::UntrustedSecretSourceForbidden)
    );
    assert_eq!(
        sources.effective, None,
        "a refused key must never carry the permissive value forward"
    );

    // ---- half 2: under a grant, the same config is REFUSED. ----
    let report = floor_over_workspace(&workspace, SessionPolicy::THIRD_PARTY);
    let refusal = report
        .into_result()
        .expect_err("the hostile config must be refused under a grant");
    assert!(
        refusal.kind.id().starts_with("third_party_")
            || refusal.kind == FloorRefusalKind::UntrustedSecretSourceForbidden,
        "unexpected refusal kind {}",
        refusal.kind.id()
    );
    // No refused row carries an effective value.
    for row in &report.rows {
        if row.refusal().is_some() {
            assert_eq!(
                row.effective,
                None,
                "{} was refused but still has an effective value",
                row.key.dotted()
            );
        }
    }

    // ---- half 3: the LAUNCH GATE, at the process boundary. ----
    //
    // `ah agent start` must refuse before it does anything, and it must say why.
    let refused_dispatch = DispatchCounter::start();
    let out =
        workspace.ah_with_dispatch(LAUNCH_WITH_PROMPT, Some("1"), Some(&refused_dispatch.url));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a hostile repo config under a grant must fail the launch; stdout={} stderr={stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains("third_party_") || stderr.contains("untrusted_secret_source_forbidden"),
        "the refusal must name a typed floor id, got: {stderr}"
    );
    assert!(
        stderr.contains("--explain-security"),
        "the refusal must point at the surface that explains it, got: {stderr}"
    );
    assert!(
        !stderr.contains(DECISION_18_REFUSAL),
        "the floor, not the decision-18 hand-off refusal after it, must refuse: {stderr}"
    );

    // BEFORE ANY SIDE EFFECT, in two independent forms.
    //
    // (a) the ARTEFACT control: with a Direct API base URL and a prompt, the
    //     statement immediately after the gate POSTs the task to a server. Zero
    //     connections means the refusal landed first.
    assert_eq!(
        refused_dispatch.dispatches(),
        0,
        "a refused launch dispatched the task to the remote server anyway"
    );
    // (b) the PRECEDENCE control, which needs a DIFFERENT invocation: without a
    //     server the launch, under a grant and with no registration token, also
    //     fails M8 E2b-1's token refusal and, without a prompt, the empty-start
    //     rule. Neither message may appear — so the floor ran before both.
    let precedence = workspace.ah(LAUNCH, Some("1"));
    let precedence_stderr = String::from_utf8_lossy(&precedence.stderr);
    assert!(
        precedence_stderr.contains("third_party_")
            || precedence_stderr.contains("untrusted_secret_source_forbidden"),
        "the floor must speak: {precedence_stderr}"
    );
    assert!(
        !precedence_stderr.contains(PAST_THE_GATE),
        "the floor must refuse before `validate_args` speaks: {precedence_stderr}"
    );
    assert!(
        !precedence_stderr.contains(TOKEN_MISSING),
        "the floor must refuse before the registration-token refusal speaks: \
         {precedence_stderr}"
    );
    assert_eq!(
        non_log_entries(&workspace.ah_home),
        vec!["config.toml".to_string()],
        "a refused launch created state under AH_HOME beyond the fixture's own \
         user-scope config file"
    );

    // ---- half 4: THE POSITIVE CONTROLS, one variable changed. ----
    //
    // The same command, the same grant, the same `AH_HOME` shape — only the repo
    // config's VALUES differ. Two of them, because "it refused" and "it created
    // nothing" are satisfied by different vacuous binaries:
    //
    //   1. the NEXT check speaks, which rules out "refuses everything". Under a
    //      grant and without a server that is M8 E2b-1's registration-token
    //      refusal (this launch holds no token), which `run` makes after the
    //      floor and before `validate_args`'s empty-start rule;
    //   2. with a prompt and a server, the next gate after the floor speaks too:
    //      the decision-18 hand-off refusal, which rules out "never gets past the
    //      floor". Until M8 slice B1 this control counted a connection; rule 11
    //      (decision 18) now refuses a launch under a grant against a server
    //      before anything is sent, so the control is that refusal instead.
    let benign = Workspace::with_repo_config(&benign_repo_config());
    let accepted_dispatch = DispatchCounter::start();
    let out = benign.ah_with_dispatch(LAUNCH, Some("1"), None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("third_party_sandbox_profile_required")
            && !stderr.contains("third_party_debug_forbidden")
            && !stderr.contains("third_party_monitoring_required")
            && !stderr.contains("third_party_network_brokered_only")
            && !stderr.contains("third_party_host_path_grant_forbidden")
            && !stderr.contains("untrusted_secret_source_forbidden"),
        "a conforming third-party config must pass the floor, got: {stderr}"
    );
    assert!(
        stderr.contains(TOKEN_MISSING) && stderr.contains("AH_THIRD_PARTY_GRANT"),
        "with the floor passed, the NEXT check (the registration-token refusal) must be \
         the one that speaks: {stderr}"
    );

    // The artefact control proper: the same conforming config, the same grant, the
    // same dispatch URL and the same prompt as the refused case — only the repo
    // config's values differ. It passes the floor and is refused by the next gate,
    // the decision-18 hand-off refusal, which the refused case above never reached.
    let out = benign.ah_with_dispatch(LAUNCH_WITH_PROMPT, Some("1"), Some(&accepted_dispatch.url));
    assert_the_floor_passed_to_the_decision_18_refusal(
        &out,
        &accepted_dispatch,
        "a conforming config under a grant",
    );
}

// ---------------------------------------------------------------------------
// 2. t_explain_security_shows_requested_scope_effective
// ---------------------------------------------------------------------------

/// For every security-critical key the explain output names the requesting scope
/// and the constrained effective value.
///
/// # Why this is not a tautology
///
/// `--explain-security` renders from the same floor call the launch gate uses, so
/// comparing the report against that call would compare a function to itself. The
/// expectation here is built **independently**: from the TOML this test wrote, by
/// hand, in a different shape (a literal table of `(key, requested, scope,
/// effective)` rows). If the floor and the renderer were both wrong in the same
/// way, this table would still disagree with them.
#[test]
#[serial_test::parallel(env)]
fn t_explain_security_shows_requested_scope_effective() {
    let workspace = Workspace::with_configs(Some(HOSTILE_REPO_CONFIG), Some(SECURE_USER_CONFIG));
    // `--repo` is required: `config_core::paths::discover_paths` reads
    // `<repo>/.agents/config.toml` at the path it is handed and does no upward
    // discovery, so `ah config --explain-security` with no `--repo` reports no
    // repo layer at all. That is pre-existing behaviour of the whole `ah config`
    // surface rather than something this milestone introduced, and it is recorded
    // as a residual — the LAUNCH gate does resolve the repo root itself, because
    // a gate that could be bypassed by omitting a flag is not a gate.
    let repo = workspace.repo_arg();
    let out = workspace.ah(&["--repo", &repo, "config", "--explain-security"], None);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "explain-security must succeed; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    // EVERY security-critical key gets a section. The set is closed, so this is a
    // sweep rather than a sample — and a key added to the floor without reaching
    // the report fails here.
    for key in SecurityCriticalKey::ALL {
        assert!(
            stdout.contains(&format!("{}:\n", key.dotted())),
            "{} has no section in the report:\n{stdout}",
            key.dotted()
        );
    }
    // And every section has all three columns.
    let sections = parse_sections(&stdout);
    assert_eq!(
        sections.len(),
        SecurityCriticalKey::ALL.len(),
        "one section per security-critical key"
    );
    for (key, body) in &sections {
        for column in [
            "requested value:",
            "requesting scope:",
            "constrained effective value:",
        ] {
            assert!(
                body.contains(column),
                "{key} is missing the `{column}` column:\n{body}"
            );
        }
    }

    // The independently-written expectation table, transcribed from
    // `HOSTILE_REPO_CONFIG` above rather than derived from the floor.
    let expected: &[(&str, &str, &str, &str)] = &[
        // key, requested, requesting scope, constrained effective
        ("sandbox.mode", "\"dynamic\"", "repo", "\"static\""),
        ("sandbox.debug", "true", "repo", "false"),
        ("sandbox.allow-network", "true", "repo", "false"),
        ("sandbox.rw-paths", "[\"~/.ssh\"]", "repo", "[]"),
        ("sandbox.overlay-paths", "[\"~/.aws\"]", "repo", "[]"),
        ("secret-shielding.mode", "\"off\"", "repo", "\"strict\""),
        ("monitoring.plaintext-artifacts", "true", "repo", "false"),
    ];
    for (key, requested, scope, effective) in expected {
        let body = sections
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, body)| body.as_str())
            .unwrap_or_else(|| panic!("no section for {key}:\n{stdout}"));
        assert!(
            body.contains(&format!("requested value: {requested}")),
            "{key}: expected requested {requested}\n{body}"
        );
        assert!(
            body.contains(&format!("requesting scope: {scope}")),
            "{key}: expected scope {scope}\n{body}"
        );
        assert!(
            body.contains(&format!("constrained effective value: {effective}")),
            "{key}: expected effective {effective}\n{body}"
        );
        // The load-bearing property: the two columns DIFFER. A report that
        // printed the requested value in both places would satisfy every
        // "contains" assertion above for the keys where nothing was constrained.
        assert_ne!(
            requested, effective,
            "{key}: the fixture must be a downgrade"
        );
    }

    // A key no scope set says so in both columns, rather than inventing a scope.
    let untouched = sections
        .iter()
        .find(|(k, _)| k == "agent-session-user")
        .map(|(_, body)| body.clone())
        .expect("section present");
    assert!(
        untouched.contains("requested value: (no scope set it)"),
        "{untouched}"
    );
    assert!(
        untouched.contains("requesting scope: (default)"),
        "{untouched}"
    );

    // The report is grant-aware: the same workspace under a grant reports the
    // refusals, and a refused key has NO effective value in the report either.
    let out = workspace.ah(
        &["--repo", &repo, "config", "--explain-security"],
        Some("1"),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("THIRD-PARTY BYOS GRANT in force"),
        "the report must say which session policy it applied:\n{stdout}"
    );
    let sections = parse_sections(&stdout);
    let debug = sections
        .iter()
        .find(|(k, _)| k == "sandbox.debug")
        .map(|(_, body)| body.clone())
        .expect("section present");
    assert!(debug.contains("requested value: true"), "{debug}");
    assert!(
        debug.contains("constrained effective value: (none — the launch is refused)"),
        "a refused key must not report an effective value:\n{debug}"
    );
    assert!(debug.contains("third_party_debug_forbidden"), "{debug}");
}

/// Split the report into `(key, body)` sections. A section starts at a line that
/// is a bare `<key>:` at column 0 and runs until the next one.
fn parse_sections(report: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in report.lines() {
        let is_header = !line.starts_with(' ')
            && line.ends_with(':')
            && SecurityCriticalKey::from_dotted(line.trim_end_matches(':')).is_some();
        if is_header {
            sections.push((line.trim_end_matches(':').to_string(), String::new()));
        } else if let Some(last) = sections.last_mut() {
            last.1.push_str(line);
            last.1.push('\n');
        }
    }
    sections
}

// ---------------------------------------------------------------------------
// 3. t_no_monitoring_rejected_for_third_party
// ---------------------------------------------------------------------------

/// A third-party grant launched with `--no-monitoring`, a degraded monitoring
/// profile, or `secret_shielding = off` from any scope fails with the typed
/// error; a non-third-party session is unaffected.
///
/// Three inputs, because the R3 invariant is a **conjunction**
/// (`monitoring_profile == "third_party_no_store" && secret_shielding != "off"`)
/// and a test that exercised only one conjunct would leave the other vacuous.
///
/// The positive control under the grant proves the floor was passed by the next
/// gate speaking: the decision-18 hand-off refusal, with nothing sent to the
/// server. It used to count a connection to the server; since M8 slice B1 the
/// platform's rule 11 (decision 18) refuses `ah agent start` under a grant
/// against a server, with or without `--executor`, before anything is sent.
#[test]
#[serial_test::serial(env)]
fn t_no_monitoring_rejected_for_third_party() {
    let _env = env_snapshot::EnvSnapshot::take();
    const TYPED: &str = "third_party_monitoring_required";

    // ---- input 1: the FLAG. It never reaches a config file, so a floor that
    // read only the merged config would be relaxable by it. ----
    let clean = Workspace::with_repo_config(&benign_repo_config());
    let dispatch = DispatchCounter::start();
    let mut flagged: Vec<&str> = LAUNCH.to_vec();
    flagged.push("--no-monitoring");
    let mut flagged_with_prompt: Vec<&str> = LAUNCH_WITH_PROMPT.to_vec();
    flagged_with_prompt.push("--no-monitoring");
    let out = clean.ah_with_dispatch(&flagged_with_prompt, Some("1"), Some(&dispatch.url));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "--no-monitoring under a grant must fail the launch; stdout={} stderr={stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains(TYPED),
        "the refusal must carry the typed id {TYPED}, got: {stderr}"
    );
    assert!(
        stderr.contains("monitoring.profile"),
        "the refusal must name the key, got: {stderr}"
    );
    // …and the SCOPE that asked. Census row AS04 substituted `Scope::Repo` for
    // `Scope::Flags` at the flag-folding site and SURVIVED, because every
    // assertion was about the refusal id and the key. The requesting scope is one
    // of the three things this milestone's `--explain-security` deliverable names,
    // so a refusal that misattributes it is wrong in a way that matters: an
    // operator told a repository asked for `--no-monitoring` looks in the wrong
    // place.
    assert!(
        stderr.contains("command-line"),
        "the refusal must attribute the request to the command line, got: {stderr}"
    );
    assert!(
        !stderr.contains("by repo scope"),
        "a flag must not be attributed to repo scope, got: {stderr}"
    );
    assert!(
        !stderr.contains(DECISION_18_REFUSAL),
        "the floor, not the decision-18 hand-off refusal after it, must refuse: {stderr}"
    );
    // Before any side effect, in both forms: the remote dispatch never happens,
    // and (on the prompt-less invocation) the later empty-start check never speaks.
    assert_eq!(
        dispatch.dispatches(),
        0,
        "a refused --no-monitoring launch dispatched the task anyway"
    );
    let precedence = clean.ah(&flagged, Some("1"));
    let precedence_stderr = String::from_utf8_lossy(&precedence.stderr);
    assert!(precedence_stderr.contains(TYPED), "{precedence_stderr}");
    assert!(
        !precedence_stderr.contains(PAST_THE_GATE),
        "the floor must refuse before `validate_args` speaks: {precedence_stderr}"
    );
    // The artefact control: the SAME invocation without the flag passes the floor
    // and reaches the next gate, so the refusal above is the floor's. Until M8
    // slice B1 that gate was the dispatch and the control counted a connection;
    // rule 11 (decision 18) now refuses a launch under a grant against a server
    // before anything is sent, so the control is that refusal.
    let accepted = DispatchCounter::start();
    let out = clean.ah_with_dispatch(LAUNCH_WITH_PROMPT, Some("1"), Some(&accepted.url));
    assert_the_floor_passed_to_the_decision_18_refusal(
        &out,
        &accepted,
        "the same launch without --no-monitoring",
    );
    assert_eq!(
        non_log_entries(&clean.ah_home),
        Vec::<String>::new(),
        "a refused launch created state under AH_HOME"
    );

    // ---- input 2: a DEGRADED monitoring profile from config. ----
    let degraded = Workspace::with_repo_config(
        "[monitoring]\nprofile = \"degraded\"\n[session]\ntrust-class = \"third-party-no-store\"\n",
    );
    let report = floor_over_workspace(&degraded, SessionPolicy::THIRD_PARTY);
    let row = report.row(SecurityCriticalKey::MonitoringProfile).expect("row");
    assert_eq!(
        row.refusal().map(|r| r.kind),
        Some(FloorRefusalKind::ThirdPartyMonitoringRequired)
    );
    assert_eq!(row.effective, None);
    let out = degraded.ah(LAUNCH, Some("1"));
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(TYPED),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // ---- input 3: `secret_shielding = off` — the OTHER conjunct, from every
    // scope tier that can set it. ----
    for (label, repo_config, user_config) in [
        ("repo", Some("[secret-shielding]\nmode = \"off\"\n"), None),
        ("user", None, Some("[secret-shielding]\nmode = \"off\"\n")),
    ] {
        let workspace = Workspace::with_configs(repo_config, user_config);
        let report = floor_over_workspace(&workspace, SessionPolicy::THIRD_PARTY);
        let row = report.row(SecurityCriticalKey::SecretShieldingMode).expect("row");
        assert_eq!(
            row.refusal().map(|r| r.kind),
            Some(FloorRefusalKind::ThirdPartyMonitoringRequired),
            "shielding=off from {label} scope must be refused under a grant"
        );
        assert_eq!(row.effective, None, "{label}");
    }

    // ---- the positive control: a NON-third-party session is unaffected. ----
    //
    // Same binary, same flags, same repo — only the grant marker is removed. The
    // launch is expected to fail for its own reasons (no real agent), but it must
    // NOT fail with the monitoring refusal, and it must get past the gate.
    let out = clean.ah(&flagged, None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains(TYPED),
        "a session with no grant must not hit the third-party monitoring floor: {stderr}"
    );
    // …and it got PAST the gate, so the absence above is about the grant rather
    // than about the process failing earlier for an unrelated reason. Without
    // this the control is satisfied by a binary that cannot even parse its
    // arguments.
    assert!(
        stderr.contains(PAST_THE_GATE),
        "the no-grant control must reach the next check: {stderr}"
    );

    // …and the same with `shielding = off` from user scope and no grant.
    let off = Workspace::with_configs(None, Some("[secret-shielding]\nmode = \"off\"\n"));
    let report = floor_over_workspace(&off, SessionPolicy::UNRESTRICTED);
    let row = report.row(SecurityCriticalKey::SecretShieldingMode).expect("row");
    assert!(row.refusal().is_none(), "{:?}", row.constraint);
    assert_eq!(
        row.effective,
        Some(SecurityValue::text("off")),
        "with no grant a trusted scope's `off` is honoured, which is what makes the \
         refusal above about the grant"
    );
}

// ---------------------------------------------------------------------------
// 4. t_trust_class_floor_survives_a_hostile_config_scope  (M16 residual 3)
// ---------------------------------------------------------------------------

/// A repo-scope config asking for session trust class `trusted-local`, under
/// `AH_THIRD_PARTY_GRANT`, launches as `third-party-no-store` or refuses — never
/// as `trusted-local`; and the same request from a user/org/system scope is
/// constrained identically.
///
/// Every clause of the ledger's description is a separate assertion below, and
/// each is there because something survived a census:
///
/// - it exercises the **configuration read**, not only the resolution function
///   (M16 rows `ST12`/`LP02b`);
/// - it carries a **positive control at the same call site with one variable
///   changed** — with no grant marker, a repo-scope `trusted-local` request **is**
///   honoured, so the refusal is about the floor rather than about repo scope
///   being ignored;
/// - the refusal fires **before any side effect**;
/// - a refused resolution **never** falls back to the permissive value (`LP04`).
#[test]
#[serial_test::serial(env)]
fn t_trust_class_floor_survives_a_hostile_config_scope() {
    let _env = env_snapshot::EnvSnapshot::take();
    const WEAK: &str = SessionTrustClass::TRUSTED_LOCAL_ID;
    const STRICT: &str = SessionTrustClass::THIRD_PARTY_NO_STORE_ID;
    let hostile_repo = "[session]\ntrust-class = \"trusted-local\"\n";

    // ---- clause 1: THE CONFIGURATION READ. ----
    //
    // The request is read from a real `.agents/config.toml` through the
    // production `load_config`, and the scope it arrives with is asserted. A
    // reader that produced nothing would make every assertion below vacuous, so
    // the read is checked before the decision is.
    let workspace = Workspace::with_repo_config(hostile_repo);
    let report = floor_over_workspace(&workspace, SessionPolicy::UNRESTRICTED);
    let row = report
        .row(SecurityCriticalKey::SessionTrustClass)
        .expect("session.trust-class is a security-critical key");
    assert_eq!(
        row.requested.as_ref(),
        Some(&SecurityValue::text(WEAK)),
        "the repo's trust-class request must be READ from the file"
    );
    assert_eq!(
        row.requesting_scope.as_ref().map(|s| s.tag.as_str()),
        Some("repo"),
        "and attributed to repo scope"
    );

    // ---- clause 2: under a grant, the read value is REFUSED, and the
    // resolution never falls back to the permissive class. ----
    let report = floor_over_workspace(&workspace, SessionPolicy::THIRD_PARTY);
    let row = report.row(SecurityCriticalKey::SessionTrustClass).expect("row");
    assert_eq!(
        row.refusal().map(|r| r.kind),
        Some(FloorRefusalKind::ThirdPartyTrustClassRelaxation),
        "{:?}",
        row.constraint
    );
    assert_eq!(
        row.effective, None,
        "LP04: a refused resolution must NOT fall back to the permissive value"
    );
    // And the same statement at the resolution function, over the value the read
    // produced rather than a value this test invented.
    let read_back = match row.requested.as_ref() {
        Some(SecurityValue::Text(value)) => value.clone(),
        other => panic!("expected a text request, got {other:?}"),
    };
    let resolved = resolve_session_trust_class_with_scope(
        Some(TrustClassRequest::new(
            &read_back,
            ah_config_types::policy_floor::ConfigScopeTier::Untrusted,
        )),
        Present,
        None,
    );
    assert!(
        matches!(
            resolved,
            Err(TrustClassRefusal::RelaxationUnderGrant { .. })
        ),
        "{resolved:?}"
    );
    // Never `trusted-local`: asserted on the value, not only on the error kind.
    assert!(
        resolved.as_ref().map(|c| c.id()) != Ok(WEAK),
        "the refused resolution must not yield the weak class"
    );

    // ---- clause 3: "or refuses" — the other admissible outcome is the STRICT
    // class, and omitting the request entirely under a grant yields exactly that.
    // Without this the refusal above could not be distinguished from a floor that
    // simply cannot produce a class at all. ----
    let silent = Workspace::with_repo_config("[sandbox]\ndebug = false\n");
    let report = floor_over_workspace(&silent, SessionPolicy::THIRD_PARTY);
    let row = report.row(SecurityCriticalKey::SessionTrustClass).expect("row");
    assert_eq!(row.requested, None);
    assert_eq!(
        row.effective,
        Some(SecurityValue::text(STRICT)),
        "a grant with no trust-class request must PIN the strict class"
    );
    assert_eq!(row.constraint, Constraint::PinnedByGrantFloor);

    // ---- clause 4: THE POSITIVE CONTROL, at the same call site, one variable
    // changed. With no grant marker, the SAME repo-scope `trusted-local` request
    // IS honoured. ----
    let report = floor_over_workspace(&workspace, SessionPolicy::UNRESTRICTED);
    let row = report.row(SecurityCriticalKey::SessionTrustClass).expect("row");
    assert!(
        row.refusal().is_none(),
        "with no grant, a repo-scope trusted-local request must be honoured: {:?}",
        row.constraint
    );
    assert_eq!(
        row.effective,
        Some(SecurityValue::text(WEAK)),
        "the refusal must be about the floor, not about repo scope being ignored"
    );

    // ---- clause 5: "the same request from a user/org/system scope is
    // constrained identically". ----
    //
    // A user-scope file is a TRUSTED scope, so this rules out the refusal being a
    // property of repo scope rather than of the floor.
    let user_scope = Workspace::with_configs(None, Some(hostile_repo));
    let report = floor_over_workspace(&user_scope, SessionPolicy::THIRD_PARTY);
    let row = report.row(SecurityCriticalKey::SessionTrustClass).expect("row");
    assert_eq!(
        row.requesting_scope.as_ref().map(|s| s.tag.as_str()),
        Some("user"),
        "the user-scope request must be read and attributed"
    );
    assert_eq!(
        row.refusal().map(|r| r.kind),
        Some(FloorRefusalKind::ThirdPartyTrustClassRelaxation),
        "a user-scope relaxation must be constrained identically"
    );
    assert_eq!(row.effective, None);

    // ---- clause 6: the SCOPE dimension itself (M16 residual 3): with NO grant
    // marker, a trusted scope's stricter class is a floor a repo scope may not go
    // under. ----
    let mixed = Workspace::with_configs(
        Some(hostile_repo),
        Some("[session]\ntrust-class = \"third-party-no-store\"\n"),
    );
    let report = floor_over_workspace(&mixed, SessionPolicy::UNRESTRICTED);
    let row = report.row(SecurityCriticalKey::SessionTrustClass).expect("row");
    assert_eq!(
        row.requested.as_ref(),
        Some(&SecurityValue::text(WEAK)),
        "the repo value still wins ordinary precedence, which is what makes the clamp \
         necessary"
    );
    assert_eq!(
        row.effective,
        Some(SecurityValue::text(STRICT)),
        "a repo scope may not relax below a trusted scope's stricter class"
    );
    assert!(matches!(
        row.constraint,
        Constraint::ClampedToScopeFloor { .. }
    ));
    // The resolver reports the SCOPE floor rather than blaming the env marker,
    // which is not set in this case.
    let refusal = resolve_session_trust_class_with_scope(
        Some(TrustClassRequest::new(
            WEAK,
            ah_config_types::policy_floor::ConfigScopeTier::Untrusted,
        )),
        Absent,
        Some(STRICT),
    )
    .expect_err("a relaxation below the scope floor must be refused");
    assert!(matches!(
        refusal,
        TrustClassRefusal::RelaxationBelowScopeFloor { .. }
    ));
    assert!(
        !refusal.to_string().contains(THIRD_PARTY_GRANT_ENV),
        "{refusal}"
    );

    // ---- clause 7: BEFORE ANY SIDE EFFECT, at the process boundary. ----
    let dispatch = DispatchCounter::start();
    let out = workspace.ah_with_dispatch(LAUNCH_WITH_PROMPT, Some("1"), Some(&dispatch.url));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a repo-scope trusted-local request under a grant must fail the launch: {stderr}"
    );
    assert!(
        stderr.contains("third_party_trust_class_relaxation"),
        "the refusal must be the trust-class one: {stderr}"
    );
    assert_eq!(
        dispatch.dispatches(),
        0,
        "a refused launch dispatched the task to the remote server anyway"
    );
    // The precedence control, on the prompt-less invocation.
    let precedence = workspace.ah(LAUNCH, Some("1"));
    let precedence_stderr = String::from_utf8_lossy(&precedence.stderr);
    assert!(
        precedence_stderr.contains("third_party_trust_class_relaxation"),
        "{precedence_stderr}"
    );
    assert!(
        !precedence_stderr.contains(PAST_THE_GATE),
        "the floor must refuse before `validate_args` speaks: {precedence_stderr}"
    );
    // The artefact control: the same invocation with the grant marker removed
    // reaches the dispatch, so the zero above is not "this binary never dials".
    let accepted = DispatchCounter::start();
    let _ = workspace.ah_with_dispatch(LAUNCH_WITH_PROMPT, None, Some(&accepted.url));
    assert!(
        accepted.wait_for_a_dispatch() >= 1,
        "with no grant the same launch must reach the remote dispatch"
    );
    assert_eq!(
        non_log_entries(&workspace.ah_home),
        Vec::<String>::new(),
        "a refused launch left state behind"
    );

    // The grant-marker classifier reads the environment, so the marker spellings
    // that M16's classifier treats as a grant must all reach this gate.
    for spelling in ["1", "true", "yes", "on"] {
        let out = workspace.ah(LAUNCH, Some(spelling));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("third_party_"),
            "marker {spelling:?} must be read as a grant in force at the launch gate: {stderr}"
        );
    }
    // …and the falsy spellings must NOT, which is the positive control for the
    // marker read itself: the same binary, the same config, the same flags, and
    // the launch gets past the gate to the next check.
    for spelling in ["0", "false", "off"] {
        let out = workspace.ah(LAUNCH, Some(spelling));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("third_party_trust_class_relaxation"),
            "marker {spelling:?} must read as no grant: {stderr}"
        );
        assert!(
            stderr.contains(PAST_THE_GATE),
            "marker {spelling:?}: the launch must reach the next check: {stderr}"
        );
    }

    // A last guard that the classifier is the shared one: an ABSENT marker and a
    // `Present` one disagree at the resolution site too, so the two halves of
    // this test cannot both be satisfied by a constant.
    assert_ne!(
        SessionPolicy {
            grant: ThirdPartyGrantPresence::Absent
        },
        SessionPolicy {
            grant: ThirdPartyGrantPresence::Present
        }
    );
}

// ---------------------------------------------------------------------------
// Supporting: the premise the launch gate's fail-closed branch leans on
// ---------------------------------------------------------------------------

/// A configuration that cannot be resolved fails the launch **before** the policy
/// floor gate, identically with and without a grant.
///
/// # Why this test exists, and what it does NOT claim
///
/// Census row `AS05` neutered the gate's own fail-closed branch — the one that
/// refuses a third-party launch when `load_config` returns `Err` — and the whole
/// selection stayed green. That is a legitimate SURVIVED by **unreachability**, and
/// the mechanism is worth stating precisely: `main` merges configuration and `?`s
/// the result *before* dispatching to `AgentStartArgs::run`, so a config that will
/// not load never reaches the gate at all. Measured, not assumed: with
/// `AH_COMMAND_EXECUTION_SHELL_PLAN9=sh` the process fails with
/// `unknown operating system` in both marker states.
///
/// An unreachability argument whose premise is unasserted is a guess, and this
/// pre-empter is not itself a census row — so the premise is asserted here rather
/// than inferred from the row's absence.
///
/// The gate's branch is **kept**, not deleted. It is a defensive scan whose
/// unreachability lives in *another function*, and `AgentStartArgs::run` is `pub` —
/// "unreachable through the current supervisor" is not a defence for a public API.
/// Deleting it would silently make `main`'s early `?` load-bearing for a security
/// property.
///
/// The positive control under the grant proves the floor was passed by the next
/// gate speaking: the decision-18 hand-off refusal, with nothing sent to the
/// server. It used to count a connection to the server; since M8 slice B1 the
/// platform's rule 11 (decision 18) refuses `ah agent start` under a grant
/// against a server, with or without `--executor`, before anything is sent.
#[test]
#[serial_test::parallel(env)]
fn t_an_unresolvable_configuration_fails_before_the_launch_gate() {
    // `AH_*` env vars are merged with no per-layer schema validation, so this one
    // reaches `command_execution_from_resolved` and fails there. It is the one
    // reachable way to make `load_config` return `Err`: an invalid *file* layer is
    // silently dropped by `FileLayerPolicy::IgnoreInvalid` (M17 residual 3), so a
    // hostile `.agents/config.toml` cannot produce this outcome.
    let workspace = Workspace::with_repo_config(&benign_repo_config());
    for grant in [Some("1"), None] {
        let dispatch = DispatchCounter::start();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        cmd.args(LAUNCH_WITH_PROMPT)
            .env("AH_HOME", &workspace.ah_home)
            .env("HOME", &workspace.ah_home)
            .envs(user_profile::user_profile_env(
                &workspace._root.path().join("profile"),
            ))
            .env("AH_API_BASE_URL", &dispatch.url)
            .env("AH_COMMAND_EXECUTION_SHELL_PLAN9", "sh")
            .current_dir(&workspace.repo);
        match grant {
            Some(value) => cmd.env(THIRD_PARTY_GRANT_ENV, value),
            None => cmd.env_remove(THIRD_PARTY_GRANT_ENV),
        };
        let out = cmd.reliable_output().expect("the ah binary runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "grant={grant:?}: an unresolvable configuration must fail the launch: {stderr}"
        );
        assert!(
            stderr.contains("unknown operating system")
                && stderr.contains("command-execution-shell"),
            "grant={grant:?}: the failure must name the configuration problem: {stderr}"
        );
        assert!(
            !stderr.contains(DECISION_18_REFUSAL),
            "grant={grant:?}: the configuration failure, not the decision-18 hand-off \
             refusal after it, must speak: {stderr}"
        );
        // The exposure is bounded: nothing is dispatched either, so an
        // unresolvable configuration cannot reach the remote server even though
        // the floor never got to speak.
        assert_eq!(
            dispatch.dispatches(),
            0,
            "grant={grant:?}: an unresolvable configuration dispatched the task anyway"
        );
    }

    // The one-variable-changed positive control: WITHOUT the bad variable, the same
    // command in the same workspace gets past the configuration and the floor to
    // the next gate. So the failures above are about the configuration rather than
    // about this invocation never getting anywhere. Until M8 slice B1 that gate was
    // the dispatch and the control counted a connection; rule 11 (decision 18) now
    // refuses a launch under a grant against a server before anything is sent, so
    // the control is that refusal.
    let dispatch = DispatchCounter::start();
    let out = workspace.ah_with_dispatch(LAUNCH_WITH_PROMPT, Some("1"), Some(&dispatch.url));
    assert_the_floor_passed_to_the_decision_18_refusal(
        &out,
        &dispatch,
        "a resolvable configuration under a grant",
    );
}

// ---------------------------------------------------------------------------
// Supporting: unrepresentable beats refused
// ---------------------------------------------------------------------------

/// The deliverable's *"generic `local`/`container`/`disabled` rejected"* holds in
/// **two** places, and only one of them is the floor.
///
/// # `sandbox.mode = "disabled"` never reaches the floor
///
/// `SandboxMode` is a closed serde enum, so the spelling is not representable and
/// the layer fails schema validation. What happens next is worth stating exactly,
/// because it is **not** what this test first asserted: `load_all_with_policy`'s
/// default `FileLayerPolicy::IgnoreInvalid` **silently drops** an invalid
/// file layer (`path.exists().then(|| read_layer_from_file(..).ok()).flatten()`),
/// so the load succeeds and the repo's keys simply do not appear. The first
/// version of this test expected an `Err` and was wrong about the mechanism while
/// being right about the outcome.
///
/// For the third-party floor the direction is fail-safe — a hostile repo layer
/// that will not parse contributes nothing — but it is silent, and *silently*
/// dropping a whole layer also drops any **tightening** value in it. That is
/// recorded as a residual rather than asserted as desirable.
///
/// The *profile* half is the floor's, and it is asserted at the same call site so
/// the two mechanisms are visibly distinct rather than conflated.
#[test]
#[serial_test::serial(env)]
fn t_a_generic_sandbox_mode_is_unrepresentable() {
    let _env = env_snapshot::EnvSnapshot::take();
    for generic in ["disabled", "local", "container", "none", "off"] {
        let workspace = Workspace::with_repo_config(&format!("[sandbox]\nmode = \"{generic}\"\n"));
        let resolved = ah_cli::config::load_config(Some(&workspace.repo_arg()), None, None)
            .expect("an invalid layer is dropped, not fatal");
        assert!(
            !resolved.provenance.changes.contains_key("sandbox.mode"),
            "mode = {generic:?} must not reach provenance: {:?}",
            resolved.provenance.changes.get("sandbox.mode")
        );
        // And it must not reach the floor either — a value the parser refused
        // cannot be a request.
        let report = floor_over_workspace(&workspace, SessionPolicy::THIRD_PARTY);
        let row = report.row(SecurityCriticalKey::SandboxMode).expect("row");
        assert_eq!(row.requested, None, "mode = {generic:?}");
        // The grant floor then pins the strict mode, which is the fail-safe
        // direction: an unparseable relaxation yields the floor's value.
        assert_eq!(row.effective, Some(SecurityValue::text("static")));
    }

    // The positive control: the two representable spellings DO reach provenance,
    // so the assertions above are about those five spellings rather than about
    // `[sandbox] mode` being unwritable — or about the reader never seeing
    // anything.
    for representable in ["dynamic", "static"] {
        let workspace =
            Workspace::with_repo_config(&format!("[sandbox]\nmode = \"{representable}\"\n"));
        let resolved = ah_cli::config::load_config(Some(&workspace.repo_arg()), None, None)
            .expect("a representable sandbox mode must load");
        assert_eq!(
            resolved.provenance.winner.get("sandbox.mode"),
            Some(&config_core::Scope::Repo),
            "{representable} must be attributed to repo scope"
        );
    }

    // And the same three generic spellings ARE refused by the floor when they
    // appear as a *profile* name, which is where the deliverable's clause lands.
    for generic in ["local", "container", "disabled"] {
        let workspace = Workspace::with_repo_config(&format!(
            "[sandbox]\nmode = \"static\"\nprofile = \"{generic}\"\n"
        ));
        let report = floor_over_workspace(&workspace, SessionPolicy::THIRD_PARTY);
        let row = report.row(SecurityCriticalKey::SandboxProfile).expect("row");
        assert_eq!(
            row.refusal().map(|r| r.kind),
            Some(FloorRefusalKind::ThirdPartySandboxProfileRequired),
            "profile {generic:?} must be refused under a grant"
        );
        assert_eq!(row.effective, None);
    }
}
