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
//! by the clamped typed configuration every consumer reads. The enrollment is the
//! one input given explicitly, because enrollment storage is a separate
//! deliverable: `WorkspaceResolution::resolve` takes the enrolled source exactly
//! as the enrollment record will supply it.
//!
//! No mocks. The only process-wide state touched is `AH_HOME` (the User scope's
//! file), set once at the start of the test; nextest runs every test in its own
//! process.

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
        "resolve {} enrolled={enrolled:?}\n  outcome={outcome:?}\n  winner={:?}\n  source={:?}\n  layer_errors={:?}",
        checkout.display(),
        result.provenance.winner.get("sandbox.allow-network"),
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
fn test_workspace_file_scope_trust_tier() {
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
            result.provenance.winner.get("sandbox.allow-network").copied(),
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
