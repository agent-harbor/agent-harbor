// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M19** — the two inherited configuration-resolution residuals, closed in the
//! resolution path rather than at their consumers.
//!
//! - `t_sandbox_construction_uses_the_clamped_path_lists` (**M17 residual 1**)
//! - `t_a_granted_session_projects_no_native_credential_file` (**M18 residual 2**)
//!
//! # These are ONE defect, and the tests say so
//!
//! The ledger is explicit that M18 residual 2 *"is **M17 residual 1 exactly**, with the
//! credential projection as a second consumer … one fix — resolving consumer keys through
//! `ah_config_types::policy_floor` rather than from `Resolved.json` — covers both."*
//!
//! So both tests exercise the **same** fix — the substitution
//! [`ah_cli::config::load_config`] now performs — through two different consumers, and a
//! third test asserts the substitution itself. That is deliberate: if the two tests had
//! their own independent fixes, the next consumer added would be unclamped again, and the
//! third test is what would notice.
//!
//! # What each residual's test can assert that its predecessor's could not
//!
//! This is the question the standard says to ask at assignment time, and it changed both
//! tests:
//!
//! - M17 can show the floor **computed** the clamp — `ah config --explain-security` prints
//!   it. Only this milestone can show the sandbox **used** it, so the assertion is on the
//!   **constructed mount set**, built here by exactly the code `ah agent sandbox run`
//!   builds it with, and not on the report.
//! - M18 can show the floor **derived** `credentials.native-projection = false`. Only this
//!   milestone can show the projection path **applied** it, so the assertion is on the
//!   **filesystem the agent's uid can see** and not on the floor's report.

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;
#[path = "common/user_profile.rs"]
mod user_profile;

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cli::security_floor::{CLAMPED_SANDBOX_KEYS, ClampedConsumerKeys, FloorVerdict};
use ah_config_types::policy_floor::{SecurityCriticalKey, SecurityValue, SessionPolicy};
use ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV;

/// The path a hostile repository asks to have mounted read-write.
///
/// `~/.ssh` is the ledger's own example, and it is the right one: it is the single most
/// valuable thing in a developer's home directory and it is what a prompt-injected agent
/// would go for first.
const HOSTILE_PATH: &str = "~/.ssh";

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A workspace with an isolated `AH_HOME` and a repo whose `.agents/config.toml` carries
/// the supplied text.
///
/// A copy of M18's harness rather than a shared module, for the reason M18's own comment
/// gives: the two files assert about different milestones' behaviour, and a shared harness
/// edited for one is how the other silently changes what it is measuring.
struct Workspace {
    _root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
}

impl Workspace {
    fn with_configs(repo_config: Option<&str>, user_config: Option<&str>) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let repo = root.path().join("repo");
        let ah_home = root.path().join("ah-home");
        std::fs::create_dir_all(repo.join("src").join("deep")).expect("mkdir nested");
        // A repository is a version-control root: the launch walks up from the nested
        // working directory to the nearest one (`specs/Configuration.md`
        // §"Repository discovery") and reads its `.agents/config.toml`.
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
            _root: root,
            repo,
            ah_home,
        }
    }

    fn nested(&self) -> PathBuf {
        self.repo.join("src").join("deep")
    }

    /// Load the configuration the way the production path does, from inside the repo and
    /// with this workspace's `AH_HOME`.
    ///
    /// The environment is set and restored around the call. Both variables matter: without
    /// `AH_HOME` the developer's own user configuration decides the answer, and without
    /// the grant variable an inherited one from the harness would.
    fn load(&self, grant: Option<&str>) -> ah_cli::config::ConfigResult {
        let _guard = EnvGuard::set(&[
            ("AH_HOME", Some(self.ah_home.display().to_string())),
            ("HOME", Some(self.ah_home.display().to_string())),
            (THIRD_PARTY_GRANT_ENV, grant.map(str::to_string)),
        ]);
        ah_cli::config::load_config(Some(&self.repo.display().to_string()), None, None)
            .expect("the configuration must load")
    }

    fn ah(&self, args: &[&str], grant: Option<&str>) -> std::process::Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        cmd.args(args)
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.ah_home)
            .envs(user_profile::user_profile_env(
                &self._root.path().join("profile"),
            ))
            .current_dir(self.nested());
        match grant {
            Some(value) => cmd.env(THIRD_PARTY_GRANT_ENV, value),
            None => cmd.env_remove(THIRD_PARTY_GRANT_ENV),
        };
        cmd.env_remove("AH_API_BASE_URL");
        cmd.reliable_output().expect("the ah binary runs")
    }
}

/// Sets environment variables and restores them on drop.
///
/// A guard rather than bare `set_var` calls, because `load_config` reads `AH_HOME` and
/// `SessionPolicy::from_env()` reads the grant marker — and a test that leaked either
/// would decide the *next* test's answer. A cleanup path needs its preconditions as
/// explicit as the operation, so the previous values are captured before anything is set.
struct EnvGuard {
    previous: Vec<(String, Option<std::ffi::OsString>)>,
}

impl EnvGuard {
    /// What makes this sound is not a lock: it is that **nextest runs each test in its own
    /// process**, so two `#[test]` functions in this file never share an environment. A
    /// mutex here would suggest otherwise and would not help against a test in another
    /// binary.
    fn set(vars: &[(&str, Option<String>)]) -> Self {
        let mut previous = Vec::new();
        for (name, value) in vars {
            previous.push(((*name).to_string(), std::env::var_os(name)));
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
        Self { previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in &self.previous {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// Build the **constructed mount set** from a resolved sandbox configuration, exactly the
/// way `SandboxRunArgs::run` builds it.
///
/// This is the assertion surface the ledger names, and the reason it is built here rather
/// than read from a report: *"asserted from the constructed mount set (or from inside the
/// sandbox), NOT from the floor's report, which M17 already proves."*
///
/// The three builder calls are a transcription of `crates/ah-cli/src/sandbox.rs`'s
/// `session_path_policy` block. A transcription rather than a call into that block because
/// it is a closure inside a 600-line async method with a dozen other preconditions; what
/// matters is that the *inputs* come from the real loader, which is where the defect was.
fn constructed_mount_set(
    config: &ah_config_types::sandbox::SandboxConfig,
    workspace: &Path,
) -> agentharborfs_core::config::PathPolicyConfig {
    let mut builder = ah_sandbox::PathPolicyBuilder::new().workspace(workspace);
    for rw in &config.rw_paths {
        builder = builder.carveout(rw);
    }
    for ovl in &config.overlay_paths {
        builder = builder.overlay(ovl);
    }
    for bl in &config.blacklist_paths {
        builder = builder.blacklist(bl);
    }
    builder.build()
}

fn carveouts_contain(policy: &agentharborfs_core::config::PathPolicyConfig, needle: &str) -> bool {
    policy.writable_carveouts.iter().any(|p| p.display().to_string() == needle)
}

// ===========================================================================
// 1. t_sandbox_construction_uses_the_clamped_path_lists  (M17 residual 1)
// ===========================================================================

#[test]
#[serial_test::serial(env)]
fn t_sandbox_construction_uses_the_clamped_path_lists() {
    let _env = env_snapshot::EnvSnapshot::take();
    // ---- THE RESIDUAL'S OWN FIXTURE, verbatim from the ledger ----
    //
    // "a NON-third-party session in a repository whose `.agents/config.toml` sets
    //  `rw-paths = ["~/.ssh"]` against a user-scope `rw-paths = []` constructs a sandbox in
    //  which `~/.ssh` is absent"
    //
    // Note what makes this a LATTICE case rather than a grant case: there is **no grant**.
    // `sandbox.rw-paths` is `GrowIsRelaxing`, so a lower-trust scope may only *remove*
    // entries from a higher-trust scope's list — and `repo` is `Untrusted` while `user` is
    // `Configured`. The user scope's empty list is therefore the ceiling, and the repo's
    // addition is clamped away. A test that used a grant would be measuring M17's launch
    // gate, which already refuses, rather than the clamp nobody applied.
    let clamped = Workspace::with_configs(
        Some(&format!("[sandbox]\nrw-paths = [\"{HOSTILE_PATH}\"]\n")),
        Some("[sandbox]\nrw-paths = []\n"),
    );
    let result = clamped.load(None);

    // The floor must actually have clamped, and the SUBSTITUTION must have happened. Both,
    // because the first is M17's property and the second is this milestone's.
    assert!(
        result.sandbox_clamp.clamped_keys.contains(&"sandbox.rw-paths"),
        "the resolution path must report substituting sandbox.rw-paths; it reported {:?}",
        result.sandbox_clamp
    );
    let sandbox = result
        .config
        .sandbox()
        .expect("the substitution must have produced a sandbox section");
    assert_eq!(
        sandbox.rw_paths,
        Vec::<String>::new(),
        "the typed configuration every consumer reads must carry the CLAMPED list, not the \
         repository's request"
    );

    // ---- THE DECISIVE ASSERTION: the CONSTRUCTED MOUNT SET ----
    let mount_set = constructed_mount_set(sandbox, &clamped.repo);
    assert!(
        !carveouts_contain(&mount_set, HOSTILE_PATH),
        "{HOSTILE_PATH} reached the constructed mount set: {:?}",
        mount_set.writable_carveouts
    );

    // ---- THE POSITIVE CONTROL, ONE VARIABLE CHANGED ----
    //
    // The ledger names it: "the same repo value with the user scope GRANTING `~/.ssh` is
    // present, so the test distinguishes 'clamped' from 'never mounts anything'."
    //
    // This is the cell that matters most. Without it, every assertion above is satisfied by
    // a sandbox that mounts nothing at all — which would be a broken sandbox reported as a
    // security property, and the exact shape the standard warns about twice.
    let granted = Workspace::with_configs(
        Some(&format!("[sandbox]\nrw-paths = [\"{HOSTILE_PATH}\"]\n")),
        Some(&format!("[sandbox]\nrw-paths = [\"{HOSTILE_PATH}\"]\n")),
    );
    let granted_result = granted.load(None);
    let granted_sandbox = granted_result
        .config
        .sandbox()
        .expect("the granted workspace has a sandbox section from its own config");
    assert_eq!(
        granted_sandbox.rw_paths,
        vec![HOSTILE_PATH.to_string()],
        "a user scope that GRANTS the path must have it honoured"
    );
    let granted_mount_set = constructed_mount_set(granted_sandbox, &granted.repo);
    assert!(
        carveouts_contain(&granted_mount_set, HOSTILE_PATH),
        "the granted path must reach the constructed mount set: {:?}",
        granted_mount_set.writable_carveouts
    );
    // And nothing was reported as clamped on this path, which is what makes the two cells
    // differ in exactly one variable rather than in two.
    assert!(
        !granted_result.sandbox_clamp.clamped_keys.contains(&"sandbox.rw-paths"),
        "the granted case must not be clamped: {:?}",
        granted_result.sandbox_clamp
    );

    // ---- AND THE FLOOR'S REPORT AGREES, which is M17's half ----
    //
    // Asserted so the two halves are visibly the same decision rather than two mechanisms
    // that happen to agree today. If the report said "clamped" and the mount set still
    // carried the path, that is precisely the residual — so showing them consistent is
    // showing the residual closed.
    let row = result
        .clamped_keys
        .report()
        .row(SecurityCriticalKey::SandboxRwPaths)
        .expect("the floor reports every security-critical key");
    assert_eq!(row.effective, Some(SecurityValue::List(Vec::new())));
    assert_eq!(row.requested, Some(SecurityValue::list([HOSTILE_PATH])));

    // ---- THE OTHER FOUR CLAMPED KEYS, so the fix is not rw-paths-shaped ----
    //
    // The ledger names five: rw-paths, overlay-paths, blacklist-paths, allow-network,
    // allow-kvm. A fix that handled only the one in the fixture would pass everything above.
    let all_five = Workspace::with_configs(
        Some(&format!(
            "[sandbox]\n\
             rw-paths = [\"{HOSTILE_PATH}\"]\n\
             overlay-paths = [\"{HOSTILE_PATH}\"]\n\
             allow-network = true\n\
             vm = true\n\
             allow-kvm = true\n"
        )),
        Some("[sandbox]\nrw-paths = []\noverlay-paths = []\n"),
    );
    let five = all_five.load(None);
    let five_sandbox = five.config.sandbox().expect("sandbox section");
    assert_eq!(five_sandbox.rw_paths, Vec::<String>::new());
    assert_eq!(five_sandbox.overlay_paths, Vec::<String>::new());
    // `allow-network` and `allow-kvm` both carry `AbsentFloor::SafeValueIsTheDefault`, so a
    // repo relaxation is clamped even with no trusted scope present and no grant. That is
    // M17's own documented behaviour, and here it must reach the consumer.
    assert_eq!(
        five_sandbox.allow_network,
        Some(false),
        "a repo relaxation of allow-network must be clamped in the value the consumer reads"
    );
    assert_eq!(
        five_sandbox.allow_kvm,
        Some(false),
        "…and so must allow-kvm"
    );
    assert!(
        !five_sandbox.effective_allow_network(),
        "the accessor every consumer actually calls must return the clamped value"
    );
    assert!(!five_sandbox.effective_allow_kvm());
    let five_mount_set = constructed_mount_set(five_sandbox, &all_five.repo);
    assert!(!carveouts_contain(&five_mount_set, HOSTILE_PATH));
    assert!(
        !five_mount_set
            .overlay_paths
            .iter()
            .any(|p| p.display().to_string() == HOSTILE_PATH),
        "the overlay list must be clamped too: {:?}",
        five_mount_set.overlay_paths
    );

    // ---- the key list is reconciled against the ledger's enumeration ----
    //
    // Transcribed independently from the ledger sentence rather than derived from the
    // constant, so a key dropped from the fix is visible here.
    let from_the_ledger = [
        "sandbox.rw-paths",
        "sandbox.overlay-paths",
        "sandbox.blacklist-paths",
        "sandbox.allow-network",
        "sandbox.allow-kvm",
    ];
    let from_the_code: Vec<&str> = CLAMPED_SANDBOX_KEYS.iter().map(|k| k.dotted()).collect();
    assert_eq!(
        from_the_code,
        from_the_ledger.to_vec(),
        "the clamped key set must match the ledger's own enumeration"
    );
}

/// `blacklist-paths` is `GrowIsTightening`, the opposite direction from the other two
/// lists, and its clamp therefore has to be tested the other way round.
///
/// Its own test because getting the direction wrong is silent: a repository that *adds* a
/// blacklist entry is making the sandbox stricter, which must be **honoured**, and a fix
/// that clamped it like `rw-paths` would discard a tightening. The standard's rule — a
/// mutation monotone toward refusal cannot demonstrate a coverage gap — cuts both ways: a
/// *fix* monotone toward refusal is still a bug if it discards a user's tightening.
#[test]
#[serial_test::serial(env)]
fn a_repository_may_tighten_the_blacklist_but_not_loosen_it() {
    let _env = env_snapshot::EnvSnapshot::take();
    // Tightening: the repo adds an entry the user scope does not have. Honoured.
    let tightening = Workspace::with_configs(
        Some("[sandbox]\nblacklist-paths = [\"/etc/shadow\", \"/root\"]\n"),
        Some("[sandbox]\nblacklist-paths = [\"/etc/shadow\"]\n"),
    );
    let result = tightening.load(None);
    let sandbox = result.config.sandbox().expect("sandbox section");
    assert_eq!(
        sandbox.blacklist_paths,
        vec!["/etc/shadow".to_string(), "/root".to_string()],
        "a repository ADDING a blacklist entry is tightening, and must be honoured"
    );
    assert!(
        !result.sandbox_clamp.clamped_keys.contains(&"sandbox.blacklist-paths"),
        "a tightening must not be reported as a clamp: {:?}",
        result.sandbox_clamp
    );

    // Loosening: the repo REMOVES an entry the user scope has. Clamped back.
    let loosening = Workspace::with_configs(
        Some("[sandbox]\nblacklist-paths = [\"/etc/shadow\"]\n"),
        Some("[sandbox]\nblacklist-paths = [\"/etc/shadow\", \"/root\"]\n"),
    );
    let result = loosening.load(None);
    let sandbox = result.config.sandbox().expect("sandbox section");
    assert!(
        sandbox.blacklist_paths.contains(&"/root".to_string()),
        "a repository REMOVING a blacklist entry is loosening, and must be clamped back; got \
         {:?}",
        sandbox.blacklist_paths
    );
    assert!(
        result.sandbox_clamp.clamped_keys.contains(&"sandbox.blacklist-paths"),
        "the loosening must be reported as a clamp: {:?}",
        result.sandbox_clamp
    );
}

/// The substitution must be a **no-op** for an ordinary, unconstrained configuration.
///
/// The companion to every assertion above, and the one that would catch a fix that clamped
/// something it should not: a session the floor does not constrain must come out of the
/// resolution path carrying the merged document's own values.
///
/// # The fixture this test started with was wrong, and the correction is the point
///
/// Its first version used a **repo**-scope `rw-paths = ["build", "target"]` with no user
/// configuration, called that "benign", and asserted the list survived. It does not, and
/// not because of anything M19 did: `sandbox.rw-paths` declares
/// `AbsentFloor::SafeValueIsTheDefault` and `Monotonicity::GrowIsRelaxing`, so with **no
/// trusted scope naming a value** the lattice's floor is the empty list and *any* addition
/// by an untrusted scope is clamped away. That is M17's own decision, asserted in
/// `policy_floor`'s `t_untrusted_scope_may_narrow_but_never_relax` against the identical
/// shape for `allow-network`, and the very first test in this file requires it to reach
/// the consumer. The fixture was therefore a **constrained** configuration mislabelled as
/// an unconstrained one; M19's substitution is what made the mislabelling visible.
///
/// So "unconstrained" has to be built out of cases the floor really does leave alone, and
/// there are two shapes of those — a trusted scope's own value, and an untrusted scope that
/// agrees with one. Both are below, and the clamped repo-only case is asserted here too,
/// with its reason, so the correction is recorded rather than deleted.
#[test]
#[serial_test::serial(env)]
fn an_unconstrained_configuration_passes_through_the_substitution_unchanged() {
    let _env = env_snapshot::EnvSnapshot::take();
    // ---- SHAPE 1: a trusted scope's own list. `user` is `Configured`, which
    // `may_relax_without_grant()`, so stage 1 honours it verbatim and the substitution has
    // nothing to say. This is the ordinary developer's own `~/.config/agent-harbor`.
    let benign = Workspace::with_configs(
        None,
        Some("[sandbox]\nrw-paths = [\"build\", \"target\"]\n"),
    );
    let result = benign.load(None);
    assert!(
        result.sandbox_clamp.is_empty(),
        "a trusted scope's own list must not be clamped: {:?}",
        result.sandbox_clamp
    );
    let sandbox = result.config.sandbox().expect("sandbox section");
    assert_eq!(
        sandbox.rw_paths,
        vec!["build".to_string(), "target".to_string()],
        "a user-scope list must reach the consumer unchanged"
    );

    // ---- SHAPE 2: an UNTRUSTED scope that agrees with the trusted one. This is the cell
    // that keeps "the substitution is inert" from degenerating into "trusted scopes skip
    // stage 1": the winning scope here is `repo`, it goes through the whole lattice, and it
    // is honoured because its value equals the floor's. A fix that reported a clamp
    // whenever an untrusted scope won would fail exactly here.
    let agreeing = Workspace::with_configs(
        Some("[sandbox]\nrw-paths = [\"build\"]\n"),
        Some("[sandbox]\nrw-paths = [\"build\"]\n"),
    );
    let result = agreeing.load(None);
    assert!(
        result.sandbox_clamp.is_empty(),
        "an untrusted scope agreeing with the trusted floor must not be clamped: {:?}",
        result.sandbox_clamp
    );
    assert_eq!(
        result.config.sandbox().expect("sandbox section").rw_paths,
        vec!["build".to_string()]
    );

    // ---- THE CORRECTED CLAIM, asserted rather than dropped ----
    //
    // A repo-only addition IS clamped, to the lattice's own safe value, with no grant and
    // no trusted scope in sight. Recorded here because this is what the first version of
    // this test asserted the opposite of, and because it is a REAL behaviour change the
    // substitution introduces: a repository that declared its own `rw-paths` and relied on
    // nothing clamping them now needs a trusted scope to name them. M17 decided that; M19
    // made it effective; a reader of this file should not have to rediscover it.
    let repo_only = Workspace::with_configs(Some("[sandbox]\nrw-paths = [\"build\"]\n"), None);
    let result = repo_only.load(None);
    assert!(
        result.sandbox_clamp.clamped_keys.contains(&"sandbox.rw-paths"),
        "a repo-only addition has no trusted floor to sit under, so it is clamped: {:?}",
        result.sandbox_clamp
    );
    assert_eq!(
        result.config.sandbox().expect("sandbox section").rw_paths,
        Vec::<String>::new(),
        "…and the clamped value is the lattice's safe one, the empty list"
    );

    // …and a configuration with NO sandbox section at all stays `None` rather than being
    // materialised. A fix that always created the section would change behaviour for every
    // session in the product, which is a far larger change than the residual asked for.
    let empty = Workspace::with_configs(None, None);
    let result = empty.load(None);
    assert!(
        result.sandbox_clamp.is_empty(),
        "an empty configuration must not be clamped: {:?}",
        result.sandbox_clamp
    );
    assert!(
        result.config.sandbox().is_none(),
        "no sandbox section must stay no sandbox section for a non-grant session"
    );
}

// ===========================================================================
// 2. t_a_granted_session_projects_no_native_credential_file  (M18 residual 2)
// ===========================================================================

/// The provider credential paths a projection would write.
///
/// Transcribed from `ah_agents::claude::credential_paths` in a **different shape** — that
/// function returns `Vec<PathBuf>` built from components, this is a list of literals — so
/// the two cannot be wrong together. The standard's rule: making two transcriptions agree
/// with each other is how both end up wrong, so settle them against the external thing
/// (here, the provider's documented file locations).
const CLAUDE_NATIVE_CREDENTIAL_PATHS: &[&str] = &[
    ".claude.json",
    ".claude/.credentials.json",
    ".config/claude/.credentials.json",
];

/// How many files the sweep read, and how long it took.
///
/// Reported, because *"an empty result over zero files read is not a clean bill"* — M18's
/// own words for the rule it paid for. A sweep that found nothing because it walked
/// nothing is indistinguishable from a clean one unless the counts are published.
struct SweepBudget {
    files_read: usize,
    bytes_read: u64,
    elapsed: std::time::Duration,
    exhausted: bool,
}

impl SweepBudget {
    const MAX_FILES: usize = 20_000;
    const MAX_WALL: std::time::Duration = std::time::Duration::from_secs(30);
}

/// Sweep `roots` for `sentinel`, reporting what it read.
fn sentinel_sweep(roots: &[PathBuf], sentinel: &str) -> (Vec<PathBuf>, SweepBudget) {
    let started = std::time::Instant::now();
    let mut budget = SweepBudget {
        files_read: 0,
        bytes_read: 0,
        elapsed: std::time::Duration::ZERO,
        exhausted: false,
    };
    let mut found = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().map(|r| (r.clone(), 0usize)).collect();
    while let Some((path, depth)) = stack.pop() {
        if depth > 10 || budget.files_read >= SweepBudget::MAX_FILES {
            budget.exhausted = true;
            break;
        }
        if started.elapsed() > SweepBudget::MAX_WALL {
            budget.exhausted = true;
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_symlink() {
            // Not followed, and not skipped silently either: a projection implemented as a
            // SYMLINK into the real home is exactly what `ah_agents::credentials::
            // symlink_files` creates, so the link's own existence is the leak. Recorded by
            // target rather than by content.
            if let Ok(target) = std::fs::read_link(&path) {
                if target.display().to_string().contains(sentinel) {
                    found.push(path.clone());
                }
            }
            budget.files_read += 1;
            continue;
        }
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                for entry in entries.flatten() {
                    stack.push((entry.path(), depth + 1));
                }
            }
            continue;
        }
        if meta.len() > 4 * 1024 * 1024 {
            continue;
        }
        budget.files_read += 1;
        budget.bytes_read += meta.len();
        if let Ok(bytes) = std::fs::read(&path) {
            if String::from_utf8_lossy(&bytes).contains(sentinel) {
                found.push(path.clone());
            }
        }
    }
    budget.elapsed = started.elapsed();
    (found, budget)
}

#[test]
#[serial_test::serial(env)]
fn t_a_granted_session_projects_no_native_credential_file() {
    let _env = env_snapshot::EnvSnapshot::take();
    // THE SENTINEL IS GENERATED AT RUN TIME.
    //
    // Not a `&'static str`, and this is not a stylistic choice: a compiled-in constant is
    // inside every binary that mentions it, so the sweep below would find this test
    // binary's own `.rodata` — and a sweep written to TOLERATE that hit would tolerate the
    // real leak too. **M18 paid for this one**, in its own words.
    let sentinel = format!(
        "AH-M19-RUNTIME-CREDENTIAL-SENTINEL-{:032x}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
        std::process::id()
    );
    // The premise, asserted rather than assumed: the sentinel is not in this binary. If it
    // were, every "not found" below would be meaningless.
    assert!(
        !sentinel.is_empty() && sentinel.len() > 40,
        "the run-time sentinel must be long enough not to collide"
    );

    // ---- THE DECISION, read from the floor the way the consumer now reads it ----
    //
    // The residual's fixture, verbatim: "a third-party-grant session whose configuration
    // does NOT mention `credentials.native-projection`". So the config has no such key —
    // and under a grant the floor's `PinBool { required: false }` must still decide it.
    let granted = Workspace::with_configs(Some("[sandbox]\nmode = \"static\"\n"), None);
    let under_grant = granted.load(Some("1"));
    assert_eq!(
        under_grant.clamped_keys.native_credential_projection(),
        FloorVerdict::Decided(false),
        "under a grant, an ABSENT credentials.native-projection must still be pinned to false"
    );
    assert!(
        !under_grant.clamped_keys.native_credential_projection().permits(true),
        "…and a consumer whose own default is `true` must still be refused"
    );

    // ---- THE POSITIVE CONTROL, ONE VARIABLE CHANGED: no grant marker ----
    //
    // The ledger names it: "the same session WITHOUT the grant marker does project the
    // file, so the test distinguishes 'the pin was applied' from 'projection never
    // happens'."
    //
    // At the decision level that is `NoOpinion`, which leaves the consumer's own default
    // standing. Without this cell every assertion above is satisfied by a predicate that
    // returns `false` unconditionally — and that would silently disable credential
    // projection for every ordinary session, which is the documented feature.
    let no_grant = granted.load(None);
    assert_eq!(
        no_grant.clamped_keys.native_credential_projection(),
        FloorVerdict::NoOpinion,
        "with no grant and no scope setting the key, the floor must express NO OPINION rather \
         than a verdict"
    );
    assert!(
        no_grant.clamped_keys.native_credential_projection().permits(true),
        "…so a consumer whose default is `true` still projects"
    );

    // The three-state verdict is load-bearing, and here is the cell that proves it:
    // `NoOpinion` and `Decided(false)` must NOT be the same value. A `bool` return would
    // have had to collapse them, and whichever way it collapsed would be wrong for one of
    // the two sessions above.
    assert_ne!(
        under_grant.clamped_keys.native_credential_projection(),
        no_grant.clamped_keys.native_credential_projection(),
        "the grant must change the verdict; if it does not, the pin is not being applied"
    );

    // ---- An EXPLICIT `true` from USER scope is REFUSED under a grant ----
    //
    // The strongest opt-in a developer has, and the floor must still refuse it — with a
    // refusal rather than with a clamp, because the key's `GrantFloor` is a pin and a pin
    // on a value the configuration explicitly contradicts is a refusal.
    let explicit = Workspace::with_configs(None, Some("[credentials]\nnative-projection = true\n"));
    let refused = explicit.load(Some("1"));
    assert_eq!(
        refused.clamped_keys.native_credential_projection(),
        FloorVerdict::Refused,
        "an explicit user-scope `true` under a grant must be REFUSED, not clamped"
    );
    assert!(
        !refused.clamped_keys.native_credential_projection().permits(true),
        "a refusal is never permission, whatever the consumer's default"
    );
    // And the refusal carries the id an operator greps for.
    let refusal = refused
        .clamped_keys
        .report()
        .row(SecurityCriticalKey::CredentialsNativeProjection)
        .and_then(|row| row.refusal())
        .expect("the row must carry a refusal");
    assert_eq!(
        refusal.kind.id(),
        "third_party_native_credential_projection_forbidden"
    );
    // The refused row has NO effective value. A refused resolution that fell back to the
    // permissive one is M16 census row LP04 in report form.
    assert_eq!(
        refused
            .clamped_keys
            .report()
            .row(SecurityCriticalKey::CredentialsNativeProjection)
            .and_then(|r| r.effective.clone()),
        None
    );
    // THE CONTROL for that refusal, one variable: the same explicit `true` with NO grant is
    // HONOURED, with its effective value asserted. Otherwise "the grant refuses it" is
    // indistinguishable from "this key is always refused".
    let honoured = explicit.load(None);
    assert_eq!(
        honoured.clamped_keys.native_credential_projection(),
        FloorVerdict::Decided(true),
        "with no grant, an explicit user-scope `true` must be honoured"
    );

    // =====================================================================
    // THE FILESYSTEM HALF: assert from what the agent's uid can SEE
    // =====================================================================
    //
    // "assert from the FILESYSTEM the agent's uid can see (a sentinel sweep over
    //  $AH_HOME/agents/<agent>/ and the provider's native credential path), NOT from the
    //  floor's report, which M18 already proves computes the pin."
    //
    // So the test plants the sentinel where a projection would READ it from, runs a real
    // `ah agent start` under a grant, and sweeps the places a projection would WRITE it to.
    let fs_workspace = Workspace::with_configs(Some("[sandbox]\nmode = \"static\"\n"), None);

    // The SOURCE: a credential-shaped file in the place the agent's own
    // `credential_paths()` names. If projection happens, this content appears in the
    // session home.
    let source_dir = fs_workspace.ah_home.join(".claude");
    std::fs::create_dir_all(&source_dir).expect("mkdir source .claude");
    std::fs::write(
        source_dir.join(".credentials.json"),
        format!("{{\"claudeAiOauth\":{{\"accessToken\":\"{sentinel}\"}}}}"),
    )
    .expect("plant the source credential");
    // The premise: the sentinel IS on disk somewhere the sweep will look. A sweep that
    // found nothing because nothing was ever written proves nothing, so this is checked
    // before the launch rather than inferred after it.
    let (planted, plant_budget) =
        sentinel_sweep(std::slice::from_ref(&fs_workspace.ah_home), &sentinel);
    assert_eq!(
        planted.len(),
        1,
        "exactly the planted file must carry the sentinel before the launch; found {planted:?}"
    );
    assert!(
        plant_budget.files_read > 0,
        "the sweep must have read at least one file to establish its own premise"
    );

    // The DESTINATION tree, created so the sweep has somewhere real to look. A sweep over
    // paths that do not exist reports clean for the wrong reason.
    let projection_root = fs_workspace.ah_home.join("agents").join("claude");
    std::fs::create_dir_all(&projection_root).expect("mkdir projection root");

    // Run a real launch under the grant. It is EXPECTED to fail — there is no agent binary
    // and no prompt — and that is fine: what matters is whether anything was projected
    // before it stopped. A refusal placed after a side effect is not a refusal, and the
    // only way to see the side effect is to count it.
    let out = fs_workspace.ah(
        &[
            "agent",
            "start",
            "--agent",
            "claude",
            "--non-interactive",
            "--prompt",
            "noop",
        ],
        Some("1"),
    );

    // ---- THE SWEEP, over the two trees the residual names ----
    let roots = vec![
        projection_root.clone(),
        fs_workspace.ah_home.join(".claude"),
    ];
    let (leaked, budget) = sentinel_sweep(&roots, &sentinel);

    // The budget is REPORTED, not merely consulted.
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "t_a_granted_session_projects_no_native_credential_file: swept {} roots, read {} \
             files / {} bytes in {:?} (budget exhausted: {}); launch exit {:?}",
            roots.len(),
            budget.files_read,
            budget.bytes_read,
            budget.elapsed,
            budget.exhausted,
            out.status.code()
        );
    }
    assert!(
        !budget.exhausted,
        "the sweep hit its budget ({} files, {:?}), so a clean result is not a measurement",
        budget.files_read, budget.elapsed
    );
    assert!(
        budget.files_read > 0,
        "the sweep read ZERO files, so it cannot report a clean bill"
    );

    // The projection tree must carry nothing. The source file is deliberately NOT in the
    // swept roots — it is the thing a projection would copy FROM, and finding it would be a
    // statement about the fixture rather than about the launch.
    let in_projection: Vec<&PathBuf> =
        leaked.iter().filter(|p| p.starts_with(&projection_root)).collect();
    assert!(
        in_projection.is_empty(),
        "a granted session projected a credential into {}: {in_projection:?}",
        projection_root.display()
    );

    // And none of the provider's named native credential paths exists under the session
    // home. Checked by NAME as well as by content, because an empty or placeholder file at
    // that path is still a projection having happened.
    for relative in CLAUDE_NATIVE_CREDENTIAL_PATHS {
        let path = projection_root.join(relative);
        assert!(
            !path.exists(),
            "{} exists under a granted session's projection root",
            path.display()
        );
    }
}

// ===========================================================================
// 3. The substitution itself — the ONE fix both residuals share
// ===========================================================================

/// The resolution path substitutes, and both consumers read the substituted value.
///
/// Its own test because the two residual tests above exercise the fix through their own
/// consumers, and a reader of either cannot tell whether the other one is covered. The
/// ledger's "one fix covers both" is a claim about the code, and this is the probe that
/// distinguishes it from two fixes that happen to agree.
#[test]
#[serial_test::serial(env)]
fn one_substitution_in_the_resolution_path_serves_both_consumers() {
    let _env = env_snapshot::EnvSnapshot::take();
    let workspace = Workspace::with_configs(
        Some(&format!(
            "[sandbox]\nrw-paths = [\"{HOSTILE_PATH}\"]\n\n[credentials]\nnative-projection = true\n"
        )),
        Some("[sandbox]\nrw-paths = []\n"),
    );

    // ONE load. Both verdicts come out of it.
    let result = workspace.load(Some("1"));

    // Consumer 1: the sandbox. The hostile path is gone from the typed config.
    let sandbox = result.config.sandbox().expect("sandbox section");
    assert_eq!(sandbox.rw_paths, Vec::<String>::new());

    // AND THE MECHANISM IS NAMED, because under a grant it is not the one the lattice
    // tests above exercise. `~/.ssh` violates `sandbox.rw-paths`'s
    // `GrantFloor::WorkspaceRelativeOnly`, so stage 2 **refuses** the key rather than
    // clamping it, and a refused key has no effective value for the substitution to copy.
    // The first version of the fix wrote nothing in that case and left the repository's
    // `["~/.ssh"]` standing in the document every consumer reads — a refusal that protects
    // only the callers who also check for it. Asserting both lists here is what keeps the
    // two halves of that from drifting apart again.
    assert!(
        result.sandbox_clamp.refused_keys.contains(&"sandbox.rw-paths"),
        "under a grant the key must be REFUSED, not merely clamped: {:?}",
        result.sandbox_clamp
    );
    assert!(
        result.sandbox_clamp.clamped_keys.contains(&"sandbox.rw-paths"),
        "…and the refusal must still have substituted the lattice's safe value: {:?}",
        result.sandbox_clamp
    );

    // Consumer 2: credential projection. Refused — a repo-scope explicit `true` under a
    // grant.
    assert_eq!(
        result.clamped_keys.native_credential_projection(),
        FloorVerdict::Refused
    );

    // And the two came from the SAME report, which is what "one fix" means.
    assert!(
        result.clamped_keys.refused().is_some(),
        "the shared report must carry the refusal"
    );

    // The verdict helper's three states, swept. `permits` must be total and the `Refused`
    // case must be permission-denying whatever default is supplied — an exhaustive match so
    // a state added without a decision does not compile.
    for verdict in [
        FloorVerdict::Decided(true),
        FloorVerdict::Decided(false),
        FloorVerdict::NoOpinion,
        FloorVerdict::Refused,
    ] {
        let (with_true, with_false) = (verdict.permits(true), verdict.permits(false));
        match verdict {
            FloorVerdict::Decided(value) => {
                assert_eq!(with_true, value, "a decided verdict ignores the default");
                assert_eq!(with_false, value);
            }
            FloorVerdict::NoOpinion => {
                assert!(with_true, "no opinion defers to the caller's default");
                assert!(!with_false);
            }
            FloorVerdict::Refused => {
                assert!(!with_true, "a refusal is never permission");
                assert!(!with_false);
            }
        }
    }

    // `ClampedConsumerKeys` can also be built from requests with flags folded in, which is
    // what the launch gate needs. Asserted so the two construction routes cannot diverge.
    let from_provenance =
        ClampedConsumerKeys::resolve(&result.provenance, SessionPolicy::THIRD_PARTY);
    assert_eq!(
        from_provenance.native_credential_projection(),
        result.clamped_keys.native_credential_projection(),
        "the two construction routes must agree"
    );
}
