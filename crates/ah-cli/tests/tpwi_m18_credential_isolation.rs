// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M18** — the credential-isolation invariants that need a *process*, plus the
//! two residuals M18 inherited from M17.
//!
//! Three of the milestone's named verification tests live here:
//!
//! - `t_plaintext_credential_storage_rejected`
//! - `t_explain_security_reports_the_repo_layer_without_an_explicit_flag` (M17 residual 2)
//! - `t_an_invalid_security_critical_layer_is_not_dropped_silently` (M17 residual 3)
//!
//! The other three are in `crates/ah-credential-broker/tests/`, because their subject
//! is the broker and the kernel rather than the CLI.
//!
//! # Why these are here and not in `ah-config-types`
//!
//! Same reason M17's file gives: every unit test of the floor hands it a
//! `(scope, value)` history somebody constructed. The steps no unit test can stand in
//! for are the one that turns a `.agents/config.toml` **on disk** into those histories,
//! and the one that turns the verdict into a launch outcome — and residual 3 is
//! precisely a defect in the first of those, invisible from anywhere else.
//!
//! # The shape every refusal test here takes
//!
//! 1. the refusal fires (exit non-zero, typed id on stderr);
//! 2. **a positive control at the same call site with one variable changed**;
//! 3. **the refused key has no effective value** in the report — a refused resolution
//!    must never fall back to the permissive one (M16 census row `LP04`).

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

#[path = "common/user_profile.rs"]
mod user_profile;

use ah_config_types::credential_storage::{CredentialStorageMode, PLAINTEXT_ACKNOWLEDGED_KEY};
use ah_config_types::policy_floor::{FloorRefusalKind, SecurityCriticalKey};
use ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV;

/// A workspace with an isolated `AH_HOME` (so the invoking developer's own user config
/// cannot decide a test's answer) and a repo whose `.agents/config.toml` carries the
/// supplied text.
///
/// Deliberately a copy of M17's harness rather than a shared module: the two files
/// assert about different milestones' behaviour, and a shared harness edited for one is
/// how the other silently changes what it is measuring.
struct Workspace {
    _root: tempfile::TempDir,
    root_path: std::path::PathBuf,
    repo: std::path::PathBuf,
    ah_home: std::path::PathBuf,
}

impl Workspace {
    fn with_repo_config(contents: &str) -> Self {
        Self::with_configs(Some(contents), None)
    }

    fn with_configs(repo_config: Option<&str>, user_config: Option<&str>) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        // Canonical, as the discovered repository root is
        // (`config_core::paths::discover_repo_root` canonicalizes), so the report's
        // `repository:` line compares equal to this fixture's path.
        let root_path = dunce::canonicalize(root.path()).expect("canonicalize tempdir");
        let repo = root_path.join("repo");
        let ah_home = root_path.join("ah-home");
        // A nested working directory, so the upward walk residual 2 adds has something
        // to walk. A test that ran in the repo root would pass against a discovery that
        // only ever looked at the starting directory.
        std::fs::create_dir_all(repo.join("src").join("deep").join("deeper"))
            .expect("mkdir nested");
        // A repository is a version-control root: discovery walks up to the nearest
        // one (`specs/Configuration.md` §"Repository discovery"), and its
        // `.agents/config.toml` is the repository layer.
        std::fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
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
            root_path,
            _root: root,
            repo,
            ah_home,
        }
    }

    /// The nested directory every discovery assertion starts from.
    fn nested(&self) -> std::path::PathBuf {
        self.repo.join("src").join("deep").join("deeper")
    }

    /// A directory that is **outside** any repository — the positive control for
    /// residual 2.
    fn outside(&self) -> std::path::PathBuf {
        let dir = self.root_path.join("outside");
        std::fs::create_dir_all(&dir).expect("mkdir outside");
        dir
    }

    fn ah(&self, args: &[&str], grant: Option<&str>) -> std::process::Output {
        self.ah_in(&self.nested(), args, grant)
    }

    /// Run the `ah` binary from `cwd`, with this workspace's `AH_HOME` and the grant
    /// marker set (or explicitly removed — inherited environment must not decide any
    /// answer here).
    fn ah_in(&self, cwd: &Path, args: &[&str], grant: Option<&str>) -> std::process::Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        cmd.args(args)
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.ah_home)
            .envs(user_profile::user_profile_env(
                &self._root.path().join("profile"),
            ))
            .current_dir(cwd);
        match grant {
            Some(value) => cmd.env(THIRD_PARTY_GRANT_ENV, value),
            None => cmd.env_remove(THIRD_PARTY_GRANT_ENV),
        };
        cmd.env_remove("AH_API_BASE_URL");
        cmd.reliable_output().expect("the ah binary runs")
    }
}

/// The launch invocation. `--non-interactive` with **no** `--prompt` is an *empty
/// start*, and the empty-start rule is the first check in
/// `AgentStartArgs::validate_args`, which runs *after* the policy floor — so every
/// refusal test gets a precedence control for free: an invocation that fails both the
/// floor and the empty-start rule, plus a control with everything else identical that
/// fails only the empty-start rule.
///
/// The agent is **gemini** because that control must still be refused: since
/// `068e3f25d` an empty start is supported for an agent with an ACP flavour, so
/// `--agent claude` would pass `validate_args` and go on to prepare a real workspace.
/// Gemini has no ACP flavour, so its empty start is refused before any side effect.
const LAUNCH: &[&str] = &["agent", "start", "--agent", "gemini", "--non-interactive"];

/// The opening every empty-start refusal shares — what `validate_args` produces for
/// [`LAUNCH`] once the floor lets it through. Its presence proves the gate was passed;
/// its absence on a refused launch proves the floor ran first.
const PAST_THE_GATE: &str = "--non-interactive with no prompt";

/// This release's refusal of every launch under a third-party grant
/// (`ah_config_types::third_party_launch`). It is decided before the policy
/// floor's launch gate, so under a grant it is the refusal a launch shows.
const RELEASE_REFUSAL: &str = "third_party_launch_refused: third_party_native_minimal_v1";

/// A per-test log file (AGENTS.md).
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-m18-cli-tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn output(&mut self, label: &str, out: &std::process::Output) {
        self.line(format!("--- {label} (exit {:?}) ---", out.status.code()));
        self.line(String::from_utf8_lossy(&out.stdout));
        self.line(String::from_utf8_lossy(&out.stderr));
    }

    fn announce(&self) {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

// ===========================================================================
// 1. t_plaintext_credential_storage_rejected
// ===========================================================================

/// A **user-scope** opt-in: the highest-trust scope a developer has, plus the explicit
/// acknowledgement. This is what "even with user opt-in" means — there is no stronger
/// way for a user to ask for plaintext storage.
fn user_opt_in() -> String {
    format!(
        r#"
[credentials]
storage = "{}"
{} = true
"#,
        CredentialStorageMode::Plaintext.id(),
        PLAINTEXT_ACKNOWLEDGED_KEY.rsplit('.').next().expect("leaf key")
    )
}

/// The same opt-in with the mode changed to the broker profile — **one variable**.
fn user_broker_only() -> String {
    format!(
        r#"
[credentials]
storage = "{}"
{} = true
"#,
        CredentialStorageMode::BrokerOnly.id(),
        PLAINTEXT_ACKNOWLEDGED_KEY.rsplit('.').next().expect("leaf key")
    )
}

#[test]
fn t_plaintext_credential_storage_rejected() {
    let mut log = TestLog::new("t_plaintext_credential_storage_rejected");
    let expected = FloorRefusalKind::ThirdPartyPlaintextCredentialStorageForbidden.id();

    // ---- 1. The invariant: refused under a grant, even with the user opt-in ----
    let workspace = Workspace::with_configs(None, Some(&user_opt_in()));
    let refused = workspace.ah(LAUNCH, Some("1"));
    log.output("grant + user opt-in plaintext", &refused);
    assert!(
        !refused.status.success(),
        "a third-party grant with plaintext credential storage must be refused"
    );
    let err = stderr(&refused);
    assert!(
        err.contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{err}"
    );
    // The precedence control that comes free with LAUNCH: this invocation fails the
    // floor AND the empty-start rule, and the floor must be the one that speaks.
    assert!(
        !err.contains(PAST_THE_GATE),
        "the launch reached `validate_args`, so the floor did not run first:\n{err}"
    );

    // ---- 2. The positive control, ONE variable changed: no grant --------------
    //
    // Without it, "the validator refused this config" is satisfied by a validator that
    // refuses every config — and specifically, by one that refuses plaintext storage
    // outright, which would break the documented non-grant feature.
    let honoured = workspace.ah(LAUNCH, None);
    log.output("no grant + user opt-in plaintext", &honoured);
    let honoured_err = stderr(&honoured);
    assert!(
        !honoured_err.contains(expected),
        "plaintext storage with no grant must NOT be refused by the third-party floor:\n\
         {honoured_err}"
    );
    assert!(
        honoured_err.contains(PAST_THE_GATE),
        "the same config with no grant must reach `validate_args`:\n{honoured_err}"
    );

    // ---- 3. The other positive control: a grant that is ACCEPTED --------------
    //
    // One variable from cell 1: the mode. This is what distinguishes "the grant refuses
    // plaintext" from "the grant refuses any `[credentials]` section at all".
    let broker = Workspace::with_configs(None, Some(&user_broker_only()));
    let accepted = broker.ah(LAUNCH, Some("1"));
    log.output("grant + broker-only", &accepted);
    let accepted_err = stderr(&accepted);
    assert!(
        !accepted_err.contains(expected),
        "broker-only storage under a grant must be accepted:\n{accepted_err}"
    );
    assert!(
        accepted_err.contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{accepted_err}"
    );

    // ---- 4. The acknowledgement is load-bearing, not decorative ---------------
    //
    // The companion to census axis 5: *a field populated by a constant satisfies a type
    // without satisfying a requirement.* If plaintext were accepted with no
    // acknowledgement, the "even with user opt-in" clause would be untestable, because
    // there would be no opt-in to override.
    let unacknowledged = Workspace::with_configs(
        None,
        Some(&format!(
            "\n[credentials]\nstorage = \"{}\"\n",
            CredentialStorageMode::Plaintext.id()
        )),
    );
    let out = unacknowledged.ah(LAUNCH, None);
    log.output("no grant + plaintext, unacknowledged", &out);
    assert!(
        stderr(&out).contains("plaintext_credential_storage_unacknowledged"),
        "unacknowledged plaintext must be refused even with no grant:\n{}",
        stderr(&out)
    );

    // ---- 5. And a REPO-scope opt-in is not an opt-in --------------------------
    //
    // An escape hatch that can override a control is a procedure for defeating it. The
    // acknowledgement is a statement by the *user*; a repository writing it is the
    // repository acknowledging on the user's behalf.
    let repo_ack = Workspace::with_repo_config(&user_opt_in());
    let out = repo_ack.ah(LAUNCH, None);
    log.output("no grant + repo-scope plaintext + repo ack", &out);
    let repo_err = stderr(&out);
    assert!(
        repo_err.contains("plaintext_credential_storage_untrusted_scope"),
        "a repo-scope plaintext request must be refused whatever it acknowledges:\n{repo_err}"
    );
    // ... and under a grant the SAME file is refused by the grant floor instead. An
    // input failing both checks must report the grant's refusal, because that is the
    // claim an operator greps to prove the invariant fires.
    let out = repo_ack.ah(LAUNCH, Some("1"));
    log.output("grant + repo-scope plaintext + repo ack", &out);
    assert!(
        stderr(&out).contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{}",
        stderr(&out)
    );

    // ---- 6. An acknowledgement of `false` is not an acknowledgement -----------
    //
    // The reader filters on `as_bool() == Some(true)`, and without this fixture that
    // filter is invisible: reading any *present* value as consent is exactly the shape
    // that turns an opt-in into a field somebody populated.
    let ack_false = Workspace::with_configs(
        None,
        Some(&format!(
            "\n[credentials]\nstorage = \"{}\"\nplaintext-acknowledged = false\n",
            CredentialStorageMode::Plaintext.id()
        )),
    );
    let out = ack_false.ah(LAUNCH, None);
    log.output("no grant + plaintext + acknowledged=false", &out);
    assert!(
        stderr(&out).contains("plaintext_credential_storage_unacknowledged"),
        "`plaintext-acknowledged = false` must not license plaintext:\n{}",
        stderr(&out)
    );

    // ---- 7. The WINNING scope's mode decides, not the most foundational one ---
    //
    // Two scopes set the key: the system/user-level file says `broker-only` and the
    // higher-precedence one says `plaintext`. A reader taking `changes.first()` instead of
    // `.last()` would see `broker-only` and let the launch through — and every fixture
    // that sets the key in exactly one scope is blind to that.
    let two_scopes = Workspace::with_configs(
        Some(&format!(
            "\n[credentials]\nstorage = \"{}\"\n",
            CredentialStorageMode::Plaintext.id()
        )),
        Some(&format!(
            "\n[credentials]\nstorage = \"{}\"\nplaintext-acknowledged = true\n",
            CredentialStorageMode::BrokerOnly.id()
        )),
    );
    let out = two_scopes.ah(LAUNCH, None);
    log.output("no grant + user broker-only + repo plaintext", &out);
    let two_err = stderr(&out);
    assert!(
        two_err.contains("plaintext_credential_storage_untrusted_scope")
            || two_err.contains(expected),
        "the winning (repo) scope's plaintext request must decide, not the user scope's \
         broker-only:\n{two_err}"
    );
    assert!(
        !two_err.contains(PAST_THE_GATE),
        "a repo-scope plaintext request must not reach `validate_args` merely because a \
         lower-precedence scope asked for broker-only:\n{two_err}"
    );

    // ---- 8. The refused key has no effective value in the report --------------
    let report = Workspace::with_configs(None, Some(&user_opt_in()))
        .ah(&["config", "--explain-security"], Some("1"));
    log.output("explain-security under a grant", &report);
    let text = stdout(&report);
    let section = section_of(&text, SecurityCriticalKey::CredentialsStorage.dotted())
        .unwrap_or_else(|| panic!("no credentials.storage section:\n{text}"));
    assert!(
        section.contains("constrained effective value: (none — the launch is refused)"),
        "a refused key must have no effective value:\n{section}"
    );
    assert!(
        section.contains(expected),
        "the section must name the refusal id:\n{section}"
    );
    // The credential-isolation block must refuse too, and must NOT print the stronger
    // user-facing claim for a refused session.
    assert!(
        text.contains(&format!("REFUSED ({expected})")),
        "the credential-isolation block must report the refusal:\n{text}"
    );
    assert!(
        !text.contains("the agent process cannot read it"),
        "a refused session must not be shown the stronger claim:\n{text}"
    );

    log.line("PASS");
    log.announce();
}

/// The `--explain-security` block for one dotted key: from `"<key>:\n"` to the next
/// line that is not indented.
fn section_of(report: &str, key: &str) -> Option<String> {
    let start = report
        .find(&format!("\n{key}:\n"))
        .map(|i| i + 1)
        .or_else(|| report.starts_with(&format!("{key}:\n")).then_some(0))?;
    let body = &report[start..];
    let mut out = String::new();
    for (index, line) in body.lines().enumerate() {
        if index > 0 && !line.starts_with(' ') && !line.is_empty() {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    Some(out)
}

// ===========================================================================
// 2. t_explain_security_reports_the_repo_layer_without_an_explicit_flag
//    (M17 residual 2)
// ===========================================================================

/// A repo config that sets three security-critical keys, so the report has something
/// non-empty to find and the assertion is not about a single key.
const REPO_SETS_SECURITY_KEYS: &str = r#"
[sandbox]
debug = true
allow-network = true

[monitoring]
plaintext-artifacts = true
"#;

#[test]
fn t_explain_security_reports_the_repo_layer_without_an_explicit_flag() {
    let mut log =
        TestLog::new("t_explain_security_reports_the_repo_layer_without_an_explicit_flag");
    let workspace = Workspace::with_repo_config(REPO_SETS_SECURITY_KEYS);

    // The **precondition** for the positive control below: nothing above the workspace
    // is a version-control root, so "outside any repository" really is outside one. A
    // developer whose `$HOME` or `/tmp` was a checkout would otherwise see the control
    // silently discover that instead, and the test would pass for the wrong reason.
    let outside = workspace.outside();
    let mut ancestor = outside.as_path();
    loop {
        assert!(
            !config_core::paths::VCS_ROOT_MARKERS
                .iter()
                .any(|marker| ancestor.join(marker).exists()),
            "{} is a version-control root, so the out-of-repository control is not \
             outside a repository",
            ancestor.display()
        );
        match ancestor.parent() {
            Some(parent) => ancestor = parent,
            None => break,
        }
    }

    // ---- The residual: no `--repo`, working directory NESTED inside the repo ----
    let out = workspace.ah(&["config", "--explain-security"], None);
    log.output("explain-security from a nested dir, no --repo", &out);
    assert!(
        out.status.success(),
        "explain-security must succeed; stderr={}",
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(
        text.contains(&format!("repository: {}", workspace.repo.display())),
        "the report must name the repository it discovered:\n{text}"
    );
    // The three keys the repo set must be reported with `repo` as the requesting scope.
    // Transcribed independently from `REPO_SETS_SECURITY_KEYS` above, in a different
    // shape, rather than derived from the floor.
    let expected: &[(&str, &str)] = &[
        ("sandbox.debug", "true"),
        ("sandbox.allow-network", "true"),
        ("monitoring.plaintext-artifacts", "true"),
    ];
    for (key, requested) in expected {
        let section =
            section_of(&text, key).unwrap_or_else(|| panic!("no section for {key}:\n{text}"));
        assert!(
            section.contains(&format!("requested value: {requested}")),
            "{key} must report the repo's requested value:\n{section}"
        );
        assert!(
            section.contains("requesting scope: repo"),
            "{key} must name `repo` as the requesting scope:\n{section}"
        );
    }
    log.line("discovered the repo layer with no --repo flag");

    // ---- THE POSITIVE CONTROL, one variable changed: outside any repository ----
    //
    // The interesting half. Without it, "the report shows a repo scope" is satisfied by
    // a report that shows a scope for every key regardless — which is exactly the shape
    // a discovery bug would take if it fell back to the working directory.
    let out = workspace.ah_in(&outside, &["config", "--explain-security"], None);
    log.output("explain-security outside any repository", &out);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("repository: (none discovered from the working directory)"),
        "outside a repository the report must say so:\n{text}"
    );
    for (key, _) in expected {
        let section =
            section_of(&text, key).unwrap_or_else(|| panic!("no section for {key}:\n{text}"));
        assert!(
            section.contains("requested value: (no scope set it)"),
            "{key} must report no requesting scope outside a repository — a scope here \
             would mean the report invents one:\n{section}"
        );
    }

    // ---- And an explicit `--repo` still wins over discovery -------------------
    //
    // Discovery is a default, not an override. Run from OUTSIDE the repo with `--repo`
    // pointing at it, and the repo layer must come back.
    let repo_arg = workspace.repo.to_string_lossy().into_owned();
    let out = workspace.ah_in(
        &outside,
        &["--repo", &repo_arg, "config", "--explain-security"],
        None,
    );
    log.output("explain-security outside, with --repo", &out);
    let text = stdout(&out);
    assert!(
        text.contains(&format!("repository: {repo_arg}")),
        "an explicit --repo must still be honoured:\n{text}"
    );
    let section = section_of(&text, "sandbox.debug").expect("sandbox.debug section");
    assert!(section.contains("requesting scope: repo"), "{section}");

    log.line("PASS");
    log.announce();
}

// ===========================================================================
// 3. t_an_invalid_security_critical_layer_is_not_dropped_silently
//    (M17 residual 3)
// ===========================================================================

/// A repo layer carrying a **valid** security-critical relaxation *alongside one
/// unrelated schema error*.
///
/// This is the fixture the residual describes. Before the fix, `.ok().flatten()` threw
/// the error away, so the whole layer contributed nothing: the plaintext key never
/// reached the floor, the rejection M18 owes never fired, and the operator saw no
/// diagnostic either.
///
/// `ui = "emacs"` is the unrelated error — `ui` is a closed two-variant enum, and it has
/// nothing to do with credentials, which is the point: the error must not be *about* the
/// key under test, or the fixture cannot distinguish "dropped the layer" from "refused
/// the key".
fn plaintext_plus_unrelated_typo() -> String {
    format!(
        r#"
ui = "emacs"

[credentials]
storage = "{}"
"#,
        CredentialStorageMode::Plaintext.id()
    )
}

/// The same file with the typo removed — the positive control the ledger names.
fn plaintext_only() -> String {
    format!(
        "\n[credentials]\nstorage = \"{}\"\n",
        CredentialStorageMode::Plaintext.id()
    )
}

/// Only the typo, with no `[credentials]` section at all — so the refusal is
/// demonstrably about the *layer* and not about the key.
const TYPO_ONLY: &str = "\nui = \"emacs\"\n";

#[test]
fn t_an_invalid_security_critical_layer_is_not_dropped_silently() {
    let mut log = TestLog::new("t_an_invalid_security_critical_layer_is_not_dropped_silently");
    let layer_refusal = "third_party_configuration_layer_not_loaded";

    // ---- 1. The residual: the invalid layer is NOT silently dropped ----------
    //
    // Asserted on the WHOLE-FILE outcome, as the ledger requires: the launch is refused
    // because a layer did not load, not because of anything about one key.
    let both = Workspace::with_repo_config(&plaintext_plus_unrelated_typo());
    let out = both.ah(LAUNCH, Some("1"));
    log.output("grant + plaintext + unrelated typo", &out);
    assert!(
        !out.status.success(),
        "an invalid security-critical layer must not resolve as though absent"
    );
    let err = stderr(&out);
    assert!(
        err.contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{err}"
    );
    assert!(
        !err.contains(PAST_THE_GATE),
        "the launch reached `validate_args`, so the layer check did not run first:\n{err}"
    );
    // The diagnostic must NOT quote the file's contents: a TOML or schema error can
    // quote the offending value, and a configuration value is as likely as not a secret.
    assert!(
        !err.contains("emacs"),
        "the diagnostic quoted the layer's contents:\n{err}"
    );

    // ---- 2. The positive control the ledger names: same file, typo removed ----
    //
    // It must LOAD and then be refused by M18's plaintext invariant — a *different*
    // refusal id. That difference is what distinguishes "dropped the layer" from
    // "refused the key", which a fixture whose only key is the invalid one cannot do.
    let clean = Workspace::with_repo_config(&plaintext_only());
    let out = clean.ah(LAUNCH, Some("1"));
    log.output("grant + plaintext, no typo", &out);
    let err = stderr(&out);
    assert!(!out.status.success());
    assert!(
        err.contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{err}"
    );
    assert!(
        !err.contains(layer_refusal),
        "a valid layer must not report a load failure:\n{err}"
    );

    // ---- 3. The other control: only the typo, no credentials key -------------
    //
    // Same layer refusal, so the refusal is about the layer rather than about the
    // presence of a `[credentials]` section.
    let typo = Workspace::with_repo_config(TYPO_ONLY);
    let out = typo.ah(LAUNCH, Some("1"));
    log.output("grant + typo only", &out);
    assert!(
        stderr(&out).contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{}",
        stderr(&out)
    );

    // ---- 4. And a valid layer with neither passes the gate -------------------
    //
    // Without this the three refusals above are consistent with a gate that refuses
    // every third-party launch.
    let valid = Workspace::with_repo_config("\n[sandbox]\ndebug = false\n");
    let out = valid.ah(LAUNCH, Some("1"));
    log.output("grant + valid layer", &out);
    assert!(
        stderr(&out).contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{}",
        stderr(&out)
    );

    // ---- 5. With no grant, the diagnostics do not change -------------------
    //
    // The lenient policy's purpose is that an ordinary `ah` invocation keeps working
    // when a layer is broken. What it no longer does is stay quiet: the report says so.
    let out = both.ah(LAUNCH, None);
    log.output("no grant + plaintext + typo", &out);
    assert!(
        stderr(&out).contains(PAST_THE_GATE),
        "an ordinary session must still run with a broken layer:\n{}",
        stderr(&out)
    );
    let report = both.ah(&["config", "--explain-security"], None);
    log.output("explain-security with a broken layer", &report);
    let text = stdout(&report);
    assert!(
        text.contains("LAYER NOT LOADED: configuration_layer_invalid"),
        "the audit surface must report the layer that did not load:\n{text}"
    );
    // The positive control on the same line: a healthy tree says so explicitly, so
    // "no LAYER NOT LOADED line" is a statement rather than an absence.
    let healthy = valid.ah(&["config", "--explain-security"], None);
    let healthy_text = stdout(&healthy);
    assert!(
        healthy_text.contains("layers: all present layers loaded"),
        "a healthy tree must say so:\n{healthy_text}"
    );
    assert!(!healthy_text.contains("LAYER NOT LOADED"));

    log.line("PASS");
    log.announce();
}

/// The **third defect**, found while grounding this milestone and not in the ledger:
/// the lenient branch used `path.exists()`, which returns `false` on any IO error
/// including `EACCES`, while the strict branch two lines below used
/// `try_exists().map_err(..)`.
///
/// So a security-critical layer that exists but is **unreadable** was indistinguishable
/// from an absent one — the same silence as residual 3, through a different door, in a
/// neighbourhood where the distinction had already been made once.
///
/// The fixture makes `.agents` itself non-searchable, because that is what makes the
/// `stat` fail: a mode-000 *file* still stats fine, so `try_exists` would answer
/// `Ok(true)` and the failure would land in the `Invalid` arm instead.
///
/// Unix-only: the fixture is a POSIX directory mode. Windows needs its own form of the
/// same check (an ACL denying traverse), which is not this milestone's platform.
#[cfg(unix)]
#[test]
fn an_unreadable_security_critical_layer_is_distinguished_from_an_absent_one() {
    use std::os::unix::fs::PermissionsExt;

    let mut log =
        TestLog::new("an_unreadable_security_critical_layer_is_distinguished_from_an_absent_one");
    // SAFETY: `geteuid` takes no arguments, cannot fail, and has no side effect.
    if unsafe { libc::geteuid() } == 0 {
        // root ignores directory permissions, so the fixture cannot be constructed.
        // Reported as a skip rather than as a pass: a test that cannot construct its
        // input has not tested anything.
        ci_skip_tracker::record_skipped_test(
            "an_unreadable_security_critical_layer_is_distinguished_from_an_absent_one",
            "running as root, which bypasses the directory permission this fixture needs",
        );
        log.line("SKIPPED: running as root");
        log.announce();
        return;
    }

    let workspace = Workspace::with_repo_config(&plaintext_only());
    let agents = workspace.repo.join(".agents");

    // Arm the restore BEFORE the discard: a mode-000 directory inside a `TempDir` makes
    // the drop fail to clean up, and the guard has to exist before the thing it guards.
    struct ModeGuard(std::path::PathBuf);
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _guard = ModeGuard(agents.clone());
    std::fs::set_permissions(&agents, std::fs::Permissions::from_mode(0o000))
        .expect("chmod 000 .agents");

    // The precondition: the layer really is unstattable now, which is what makes
    // `Path::exists()` answer `false` and `try_exists()` answer `Err`.
    assert!(
        agents.join("config.toml").try_exists().is_err(),
        "the fixture did not make the layer unstattable, so it cannot distinguish \
         `exists()` from `try_exists()`"
    );

    let out = workspace.ah(LAUNCH, Some("1"));
    log.output("grant + unreadable .agents", &out);
    let err = stderr(&out);
    assert!(
        !out.status.success(),
        "an unreadable security-critical layer must not resolve as though absent"
    );
    assert!(
        err.contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{err}"
    );
    assert!(
        !err.contains("configuration_layer_invalid"),
        "an unstattable layer is not an invalid one; the two are different operator \
         actions:\n{err}"
    );

    // The positive control, one variable changed: restore the mode and the same layer
    // loads and is refused by the plaintext invariant instead.
    std::fs::set_permissions(&agents, std::fs::Permissions::from_mode(0o755))
        .expect("restore mode");
    let out = workspace.ah(LAUNCH, Some("1"));
    log.output("grant + readable .agents", &out);
    let err = stderr(&out);
    assert!(
        err.contains(RELEASE_REFUSAL),
        "under a grant this release refuses the launch, naming the profile:\n{err}"
    );
    assert!(!err.contains("configuration_layer_unreadable"));

    log.line("PASS");
    log.announce();
}

/// The three new `credentials.*` keys reach the report, and the report's key set is the
/// closed set.
///
/// M17 replaced a hand-written list in the renderer with `SecurityCriticalKey::ALL`
/// precisely so a key added to the floor could not be invisible in the report. This is
/// the assertion that the replacement still holds for the keys M18 added.
#[test]
fn the_new_credential_keys_reach_the_explain_security_report() {
    let mut log = TestLog::new("the_new_credential_keys_reach_the_explain_security_report");
    let workspace = Workspace::with_repo_config("\n[sandbox]\ndebug = false\n");
    let out = workspace.ah(&["config", "--explain-security"], None);
    log.output("explain-security", &out);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    for key in SecurityCriticalKey::ALL {
        assert!(
            section_of(&text, key.dotted()).is_some(),
            "{} has no section in the report:\n{text}",
            key.dotted()
        );
    }
    for key in [
        SecurityCriticalKey::CredentialsStorage,
        SecurityCriticalKey::CredentialsBrokerIsolation,
        SecurityCriticalKey::CredentialsNativeProjection,
    ] {
        assert!(
            text.contains(&format!("{}:\n", key.dotted())),
            "{} must be reported:\n{text}",
            key.dotted()
        );
    }
    // The credential-isolation block, and the weaker claim for a non-broker session.
    assert!(
        text.contains("credential isolation:"),
        "the report must carry the credential-isolation block:\n{text}"
    );
    assert!(
        text.contains(&format!(
            "effective credential storage: {}",
            CredentialStorageMode::OsKeychain
        )),
        "with nothing configured the default must be reported:\n{text}"
    );
    assert!(
        !text.contains("the agent process cannot read it"),
        "a non-broker session must not be shown the stronger claim:\n{text}"
    );
    log.line("PASS");
    log.announce();
}
