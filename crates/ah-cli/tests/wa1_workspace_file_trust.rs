// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA1: the workspace file's trust tier belongs to the **loaded revision**, not
//! to its scope.
//!
//! `specs/Workspace-Repositories.md` §"Configuration source and precedence":
//! the workspace file is untrusted, like repo scope; enrolling a source revision
//! raises that revision to the configured tier; another revision of the same
//! source is untrusted again.
//!
//! Driven through the production resolution path
//! (`ah_cli::config::load_config_in_workspace`) over a real Git checkout, and
//! judged by the production policy floor (`ah_cli::security_floor::evaluate`) and
//! by the clamped typed configuration every consumer reads.
//!
//! - `test_workspace_file_scope_trust_tier` gives the enrollment explicitly
//!   (`WorkspaceResolution::resolve` takes the enrolled source exactly as the
//!   enrollment record supplies it), so the rule is checked on its own, across
//!   two checkouts.
//! - `test_workspace_file_trust_follows_real_enrollment` makes the enrollment
//!   with the real `ah workspace enroll` and revokes it with `ah workspace
//!   unenroll`; resolution reads the record they write
//!   (`WorkspaceResolution::detect`), and the real binary's `ah workspace show`
//!   reports the same tier.
//!
//! No mocks. The only process-wide state touched is `AH_HOME` (the User scope's
//! file and the local enrollment record), set once at the start of each test;
//! nextest runs every test in its own process.

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use ah_cli::config::{ConfigResult, WorkspaceResolution, load_config_in_workspace};
use ah_config_types::policy_floor::{
    ConfigScopeTier, SecurityCriticalKey, SecurityValue, SessionPolicy,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use config_core::Scope;
use config_core::workspace_file::{
    EnrolledSource, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Keys a workspace file may set only from a configured tier: each is a
/// relaxation of a security-critical key whose safe value is its default.
const RELAXING_KEYS: &str = "[sandbox]\nallow-network = true\nrw-paths = [\"build\"]\n";

/// A per-test log under `target/test-logs`, named on failure only.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/wa1");
        std::fs::create_dir_all(&dir).expect("log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&dir)
            .expect("log")
            .keep()
            .expect("persist log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// What the floor and the typed configuration made of the relaxing keys.
#[derive(Debug, PartialEq)]
struct Outcome {
    workspace_file_tier: ConfigScopeTier,
    allow_network: Option<SecurityValue>,
    rw_paths: Option<SecurityValue>,
    typed_allow_network: Option<bool>,
    typed_rw_paths: Vec<String>,
}

impl Outcome {
    fn accepted(&self) -> bool {
        self.allow_network == Some(SecurityValue::Bool(true))
            && self.rw_paths == Some(SecurityValue::list(["build"]))
            && self.typed_allow_network == Some(true)
            && self.typed_rw_paths == ["build"]
    }

    fn clamped(&self) -> bool {
        self.allow_network == Some(SecurityValue::Bool(false))
            && self.rw_paths == Some(SecurityValue::List(Vec::new()))
            && self.typed_allow_network != Some(true)
            && self.typed_rw_paths.is_empty()
    }
}

/// The last layer that sets `sandbox.allow-network`, whatever the floor makes of
/// its value.
fn requesting_scope(result: &ConfigResult) -> Option<Scope> {
    let history = result.provenance.changes.get("sandbox.allow-network")?;
    history.last().map(|(scope, _)| *scope)
}

fn resolve(
    checkout: &Path,
    enrolled: Option<&EnrolledSource>,
    log: &mut TestLog,
) -> (ConfigResult, Outcome) {
    let workspace =
        WorkspaceResolution::resolve(checkout, enrolled).expect("the checkout is a workspace");
    let result = load_config_in_workspace(None, None, None, &[], Some(workspace))
        .expect("configuration resolves");
    let floor = ah_cli::security_floor::evaluate(&result.provenance, SessionPolicy::UNRESTRICTED);
    let effective = |key: SecurityCriticalKey| floor.row(key).and_then(|row| row.effective.clone());
    let sandbox = result.config.sandbox();
    let outcome = Outcome {
        workspace_file_tier: result.provenance.trust_tier(Scope::WorkspaceFile),
        allow_network: effective(SecurityCriticalKey::SandboxAllowNetwork),
        rw_paths: effective(SecurityCriticalKey::SandboxRwPaths),
        typed_allow_network: sandbox.and_then(|s| s.allow_network),
        typed_rw_paths: sandbox.map(|s| s.rw_paths.clone()).unwrap_or_default(),
    };
    log.line(format!(
        "resolve {} enrolled={enrolled:?}\n  outcome={outcome:?}\n  requested by {:?}\n  source={:?}\n  layer_errors={:?}",
        checkout.display(),
        requesting_scope(&result),
        result.workspace.as_ref().map(|w| (&w.source.kind, &w.source.outcome)),
        result.layer_errors,
    ));
    (result, outcome)
}

/// Before enrollment the workspace file cannot set keys restricted to configured
/// tiers; at the enrolled revision it can; a checkout of the same source at a
/// different, unenrolled revision — and an uncommitted edit of the enrolled one —
/// is untrusted again.
///
/// Vacuity guard: in every state the workspace file is asserted to be the layer
/// that requested the keys, so a clamp cannot come from the file not loading.
///
/// Negative control: the same keys in the User scope are accepted in all states.
///
/// Falsifying mutation: deriving the tier from the scope alone — `Scope::trust_tier`
/// answering `Configured` for `WorkspaceFile` and `Provenance::trust_tier` ignoring
/// the loaded layer — accepts the keys at the unenrolled revision.
#[test]
#[serial_test::serial(env)]
fn test_workspace_file_scope_trust_tier() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("test_workspace_file_scope_trust_tier");
    let fixture = WorkspaceFixture::builder().build().expect("fixture");
    let ah_home = fixture.base.join("ah-home");
    std::fs::create_dir_all(&ah_home).expect("ah home");
    // SAFETY: set before any configuration is resolved and never changed again;
    // nextest runs this test alone in its process.
    unsafe {
        std::env::set_var("AH_HOME", &ah_home);
        std::env::remove_var("AH_THIRD_PARTY_GRANT");
    }

    let checkout = fixture.root.clone();
    let enrolled_rev = fixture
        .commit_files(
            &checkout,
            &[(WORKSPACE_FILE_PATH, RELAXING_KEYS)],
            "workspace configuration",
        )
        .expect("commit workspace file");
    let enrolled = EnrolledSource {
        locator: SourceLocator {
            repository: ".".to_string(),
            path: WORKSPACE_FILE_PATH.to_string(),
        },
        revision: SourceRevision::parse(&enrolled_rev).expect("full commit id"),
    };
    // A later revision of the same source whose workspace file is byte-for-byte
    // the enrolled one: only the revision differs.
    let later_rev = fixture
        .commit_files(
            &checkout,
            &[("NOTES.md", "a later commit\n")],
            "later commit",
        )
        .expect("later commit");
    fixture.git(&checkout, &["push", "--quiet", "origin", "main"]).expect("push");
    // Not beside the first checkout: two repositories side by side would group
    // into one workspace rooted at their parent (`specs/Workspaces.md`).
    let other_checkout = fixture.base.join("elsewhere").join("other-checkout");
    fixture.clone_remote("workspace", &other_checkout).expect("second checkout");
    assert_eq!(
        fixture.git(&other_checkout, &["rev-parse", "HEAD"]).expect("rev-parse"),
        later_rev
    );
    // The enrolled checkout goes back to the enrolled revision.
    fixture
        .git(&checkout, &["checkout", "--quiet", &enrolled_rev])
        .expect("checkout enrolled");

    let states: [(&str, &Path, Option<&EnrolledSource>, bool); 4] = [
        ("before enrollment", &checkout, None, false),
        ("at the enrolled revision", &checkout, Some(&enrolled), true),
        (
            "another checkout at an unenrolled revision",
            &other_checkout,
            Some(&enrolled),
            false,
        ),
        (
            "uncommitted edit of the enrolled revision",
            &checkout,
            Some(&enrolled),
            false,
        ),
    ];
    let mut wrong: Vec<String> = Vec::new();
    for (state, path, enrollment, trusted) in states {
        if state.starts_with("uncommitted") {
            std::fs::write(path.join(WORKSPACE_FILE_PATH), format!("{RELAXING_KEYS}\n"))
                .expect("edit workspace file");
        }
        log.line(format!("== {state}"));
        let (result, outcome) = resolve(path, enrollment, &mut log);
        // Vacuity guard: the workspace file loaded and is the requesting layer.
        assert_eq!(
            requesting_scope(&result),
            Some(Scope::WorkspaceFile),
            "[{state}] the workspace file must be the layer requesting the keys"
        );
        assert!(
            result.layer_errors.is_empty(),
            "[{state}] {:?}",
            result.layer_errors
        );
        // Collected rather than asserted at once, so a failure names every state
        // that went wrong — a scope-only tier gets more than one of them wrong.
        let (expected_tier, as_expected) = if trusted {
            (ConfigScopeTier::Configured, outcome.accepted())
        } else {
            (ConfigScopeTier::Untrusted, outcome.clamped())
        };
        if outcome.workspace_file_tier != expected_tier || !as_expected {
            wrong.push(format!(
                "{state}: expected the keys {} at tier {expected_tier}, got {outcome:?}",
                if trusted { "accepted" } else { "clamped" }
            ));
        }

        // Negative control: the same keys in the User scope are accepted in
        // every state.
        std::fs::write(ah_home.join("config.toml"), RELAXING_KEYS).expect("user config");
        let (result, outcome) = resolve(path, enrollment, &mut log);
        std::fs::remove_file(ah_home.join("config.toml")).expect("remove user config");
        assert_eq!(
            result.provenance.winner.get("sandbox.allow-network").copied(),
            Some(Scope::User),
            "[{state}] control: the User scope must be the requesting layer"
        );
        assert!(
            outcome.accepted(),
            "[{state}] control: User-scope keys must be accepted: {outcome:?}"
        );
    }
    assert!(
        wrong.is_empty(),
        "the workspace file's tier did not follow its loaded revision:\n{}",
        wrong.join("\n")
    );
}

/// Run the real `ah` binary in `cwd` with `home` as the whole user environment
/// (`HOME`, the XDG directories, `AH_HOME` — so the local enrollment record is
/// `<home>/ah/daemon.sqlite`) and every inherited `AH_*` variable removed.
fn run_ah(home: &Path, cwd: &Path, args: &[&str], log: &mut TestLog) -> std::process::Output {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("AH_") {
            cmd.env_remove(key);
        }
    }
    let output = cmd
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", home.join("ah"))
        .env("AH_LOG_LEVEL", "error")
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .reliable_output()
        .expect("run ah");
    log.line(format!(
        "$ ah {} (in {})\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        args.join(" "),
        cwd.display(),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    output
}

fn run_ah_ok(home: &Path, cwd: &Path, args: &[&str], log: &mut TestLog) -> String {
    let output = run_ah(home, cwd, args, log);
    assert!(
        output.status.success(),
        "ah {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The trust tier `ah workspace show` reports for the loaded workspace file.
fn reported_trust(show: &str) -> String {
    let line = show
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("Workspace file:"))
        .unwrap_or_else(|| panic!("no `Workspace file:` line in:\n{show}"));
    let tier = line
        .split("(trust: ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("no trust tier in {line:?}"));
    tier.to_string()
}

/// A **real** enrollment — `ah workspace enroll` recording this machine's
/// enrollment, not an injected record — makes the enrolled revision trusted;
/// another revision of the same source stays untrusted; `ah workspace
/// unenroll` takes the trust away again.
///
/// Both views are checked: the production in-process resolution
/// (`WorkspaceResolution::detect`, which reads the enrollment record through
/// `enrollment_record()`) judged by the policy floor, and the real binary's
/// `ah workspace show`.
///
/// Vacuity guard: in every state the workspace file is the layer requesting
/// the keys, and the enrollment wrote both the `.ah-workspace` identity and
/// the local record.
///
/// Negative control: the same keys in the User scope are accepted in every
/// state.
///
/// Falsifying mutation: `enrollment_record()` answering `None` again (the
/// slice-1 seam) leaves the enrolled revision untrusted, which turns the
/// "after enrollment" state red.
#[test]
#[serial_test::serial(env)]
fn test_workspace_file_trust_follows_real_enrollment() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("test_workspace_file_trust_follows_real_enrollment");
    let fixture = WorkspaceFixture::builder().build().expect("fixture");
    let home = fixture.base.join("home");
    for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
        std::fs::create_dir_all(home.join(dir)).expect("isolated home");
    }
    std::fs::write(home.join(".gitconfig"), "").expect("empty git config");
    let ah_home = home.join("ah");
    // SAFETY: set before any configuration is resolved and never changed again;
    // nextest runs this test alone in its process. The in-process resolution
    // reads the same `AH_HOME` the binary is given.
    unsafe {
        std::env::set_var("AH_HOME", &ah_home);
        std::env::remove_var("AH_DAEMON_DB_PATH");
        std::env::remove_var("AH_THIRD_PARTY_GRANT");
    }

    let checkout = fixture.root.clone();
    let enrolled_rev = fixture
        .commit_files(
            &checkout,
            &[(WORKSPACE_FILE_PATH, RELAXING_KEYS)],
            "workspace configuration",
        )
        .expect("commit workspace file");

    // In-process: the production path, reading the enrollment record.
    let resolve_here = |label: &str, log: &mut TestLog| -> Outcome {
        let workspace =
            WorkspaceResolution::detect(&checkout).expect("the checkout is a workspace");
        let result = load_config_in_workspace(None, None, None, &[], Some(workspace))
            .expect("configuration resolves");
        assert_eq!(
            requesting_scope(&result),
            Some(Scope::WorkspaceFile),
            "[{label}] the workspace file must be the layer requesting the keys"
        );
        let floor =
            ah_cli::security_floor::evaluate(&result.provenance, SessionPolicy::UNRESTRICTED);
        let effective =
            |key: SecurityCriticalKey| floor.row(key).and_then(|row| row.effective.clone());
        let sandbox = result.config.sandbox();
        let outcome = Outcome {
            workspace_file_tier: result.provenance.trust_tier(Scope::WorkspaceFile),
            allow_network: effective(SecurityCriticalKey::SandboxAllowNetwork),
            rw_paths: effective(SecurityCriticalKey::SandboxRwPaths),
            typed_allow_network: sandbox.and_then(|s| s.allow_network),
            typed_rw_paths: sandbox.map(|s| s.rw_paths.clone()).unwrap_or_default(),
        };
        log.line(format!("[{label}] in-process outcome={outcome:?}"));
        outcome
    };
    let shown_trust = |label: &str, log: &mut TestLog| -> String {
        let show = run_ah_ok(&home, &checkout, &["workspace", "show"], log);
        let tier = reported_trust(&show);
        log.line(format!("[{label}] ah workspace show trust={tier}"));
        tier
    };
    let mut wrong = Vec::new();
    let mut expect = |label: &str, trusted: bool, log: &mut TestLog| {
        let outcome = resolve_here(label, log);
        let shown = shown_trust(label, log);
        let as_expected = if trusted {
            outcome.workspace_file_tier == ConfigScopeTier::Configured
                && outcome.accepted()
                && shown == "configured"
        } else {
            outcome.workspace_file_tier == ConfigScopeTier::Untrusted
                && outcome.clamped()
                && shown == "untrusted"
        };
        if !as_expected {
            wrong.push(format!(
                "{label}: expected {}, in-process {outcome:?}, ah workspace show {shown}",
                if trusted { "trusted" } else { "untrusted" }
            ));
        }
        // Negative control: the User scope is accepted whatever the
        // workspace's enrollment.
        std::fs::write(ah_home.join("config.toml"), RELAXING_KEYS).expect("user config");
        let workspace = WorkspaceResolution::detect(&checkout).expect("workspace");
        let result = load_config_in_workspace(None, None, None, &[], Some(workspace))
            .expect("configuration resolves");
        std::fs::remove_file(ah_home.join("config.toml")).expect("remove user config");
        assert_eq!(
            result.provenance.winner.get("sandbox.allow-network").copied(),
            Some(Scope::User),
            "[{label}] control: the User scope must be the requesting layer"
        );
    };

    expect("before enrollment", false, &mut log);

    let enrolled = run_ah_ok(&home, &checkout, &["workspace", "enroll"], &mut log);
    // Vacuity guard: the enrollment really wrote the identity and the record.
    let marker = std::fs::read_to_string(checkout.join(".ah-workspace")).expect(".ah-workspace");
    assert!(
        marker.contains("id = \"ws_") && marker.contains("provisional = true"),
        "enroll must write a provisional identity offline:\n{marker}\n{enrolled}"
    );
    assert!(
        ah_home.join("daemon.sqlite").is_file(),
        "enroll must record the enrollment locally"
    );
    assert!(
        enrolled.contains(&enrolled_rev),
        "enroll must accept the loaded revision {enrolled_rev}:\n{enrolled}"
    );
    expect("after enrollment", true, &mut log);

    // Another revision of the same source, byte-for-byte the same file, is
    // not the enrolled revision.
    fixture
        .commit_files(
            &checkout,
            &[("NOTES.md", "a later commit\n")],
            "later commit",
        )
        .expect("later commit");
    expect("a later, unenrolled revision", false, &mut log);
    fixture
        .git(&checkout, &["checkout", "--quiet", &enrolled_rev])
        .expect("back to the enrolled revision");
    expect("back at the enrolled revision", true, &mut log);

    let unenrolled = run_ah_ok(&home, &checkout, &["workspace", "unenroll"], &mut log);
    assert!(unenrolled.contains("unenrolled"), "{unenrolled}");
    let marker_after =
        std::fs::read_to_string(checkout.join(".ah-workspace")).expect(".ah-workspace");
    assert_eq!(marker_after, marker, "unenrolling keeps the identity");
    expect("after unenrollment", false, &mut log);

    assert!(
        wrong.is_empty(),
        "the workspace file's tier did not follow the real enrollment:\n{}\nlog: {}",
        wrong.join("\n"),
        log.path.display()
    );
}
