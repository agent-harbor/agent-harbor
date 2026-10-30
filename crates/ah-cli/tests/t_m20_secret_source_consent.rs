// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M20** — consent-gated secret-shielding sources (M17 residual 5) and the
//! open-time half of the source check (the M17 disclosure).
//!
//! The milestone's named verification contract is
//! `t_a_trusted_scope_secret_source_outside_the_workspace_needs_consent`; the
//! other tests here are the two halves it cannot carry on its own.
//!
//! # Why these drive the production path
//!
//! M16's census rows `ST12` and `LP02b` both survived a 135-row sweep *"because
//! every test classified an already-read value and nothing read the actual
//! source."* So no test in this file hand-builds a `Provenance` or a
//! `SecretShieldingConfig` for the decision under test: each writes a real
//! `$AH_HOME/config.toml`, calls
//! [`ah_cli::agent_launchers::resolve_effective_secret_shielding`] — the single
//! resolution point `ah agent start` and every direct launcher go through — and
//! then hands the result to the real proxy-side loader,
//! `llm_api_proxy::secret_shielding::load_known_values_checked`.
//!
//! # Process-global state
//!
//! The production path reads `AH_HOME`, `HOME`, `AH_DAEMON_DB_PATH` and the
//! current directory, so the two tests that drive it mutate process-global state.
//! `cargo-nextest` runs one process per test, which is how this repository runs
//! its suites; the third test needs none of it and uses an in-memory database.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ah_cli::agent_launchers::resolve_effective_secret_shielding;
use ah_cli::secret_source_consent::{
    AH_TRUST_SECRET_SOURCES, DeclaredSecretSource, SourceConsent, declared_secret_sources,
    recorded_consent, secret_source_consent_hook_key, secret_source_context,
};
use ah_config_types::policy_floor::{ConfigScopeTier, PathSourceClass};
use ah_local_db::connection::Database;
use ah_local_db::hook_consent::HookConsentStore;
use llm_api_proxy::secret_shielding::{
    MAX_SECRET_SOURCE_FILE_BYTES, SECRET_SOURCE_OVER_SIZE_CAP, load_known_values_checked,
};
// Unix-only because their one user is: the symlink-swap assertions in
// `t_secret_sources_are_re_checked_at_open_time`, whose fixture is
// `std::os::unix::fs::symlink`. Creating a symlink on Windows needs
// `SeCreateSymbolicLinkPrivilege` or Developer Mode, so that arm is not exercised there
// (as in `llm_api_proxy::secret_shielding`'s own unit tests). The production check is
// cross-platform.
#[cfg(unix)]
use llm_api_proxy::secret_shielding::{SECRET_SOURCE_OUTSIDE_WORKSPACE, SECRET_SOURCE_SYMLINK};

/// The source text whose contents must never load without consent. Written once
/// and used for the declaration, the consent record and the assertions, so the
/// identity the consent store compares cannot drift between them.
const HOME_ANCHORED_SOURCE: &str = "~/.ssh/id_rsa";
/// The CHANGED declaration of fixture 3.
#[cfg(unix)]
const HOME_ANCHORED_SOURCE_V2: &str = "~/.ssh/id_rsa_rotated";
/// The sentinel the home-anchored key file contains. Asserting on this rather
/// than on a count is what makes "not loaded" a statement about the host secret.
const HOST_KEY_SENTINEL: &str = "HOST-KEY-MATERIAL-MUST-NOT-LOAD-0001";
/// The workspace-relative positive control's value.
const WORKSPACE_SENTINEL: &str = "workspace-relative-value-needs-no-consent";

/// A workspace with an isolated `AH_HOME`/`HOME` (so the invoking developer's own
/// config and real `~/.ssh` cannot decide an answer), a repo directory, and an
/// isolated consent database.
struct Fixture {
    _root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    #[cfg(unix)]
    db_path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let repo = root.path().join("repo");
        let ah_home = root.path().join("ah-home");
        std::fs::create_dir_all(repo.join(".agents")).expect("mkdir .agents");
        std::fs::create_dir_all(ah_home.join(".ssh")).expect("mkdir .ssh");
        let db_path = root.path().join("consent.sqlite");

        // The production path reads these.
        std::env::set_var("AH_HOME", &ah_home);
        std::env::set_var("HOME", &ah_home);
        std::env::set_var("AH_DAEMON_DB_PATH", &db_path);
        std::env::remove_var(AH_TRUST_SECRET_SOURCES);
        std::env::remove_var("AH_THIRD_PARTY_GRANT");
        // A workspace-relative source is relative to the process cwd, which for a
        // real session is the workspace.
        std::env::set_current_dir(&repo).expect("cd repo");

        Self {
            _root: root,
            repo,
            ah_home,
            #[cfg(unix)]
            db_path,
        }
    }

    /// Write `$AH_HOME/config.toml` — the **User** scope, which `config-core`
    /// resolves as a trusted (`Configured`) tier. That is the scope the ledger's
    /// deliverable names: *"a user-scope `from-files = ["~/.ssh/id_rsa"]` is
    /// accepted with no prompt."*
    fn write_user_config(&self, body: &str) {
        std::fs::write(self.ah_home.join("config.toml"), body).expect("write user config");
    }

    fn repo_arg(&self) -> String {
        self.repo.to_string_lossy().into_owned()
    }

    /// Resolve through the production path and load the declared values through
    /// the production proxy-side loader.
    fn resolve_and_load(&self) -> Loaded {
        let config = resolve_effective_secret_shielding(None, Some(&self.repo_arg()))
            .expect("resolution must succeed, not refuse the session");
        #[cfg(unix)]
        let declared_texts: Vec<String> = config
            .iter()
            .flat_map(|config| config.secrets.iter())
            .flat_map(|source| {
                source
                    .from_files
                    .iter()
                    .cloned()
                    .chain(source.from_env.iter().map(|name| format!("${name}")))
            })
            .collect();

        // The scope attribution comes from the SAME provenance the consent gate
        // read, through the production helper, not from a map the test built.
        let result =
            ah_cli::config::load_config(Some(&self.repo_arg()), None, None).expect("config loads");
        let decisions =
            ah_cli::secret_source_consent::resolve_secret_source_decisions(&result.provenance);
        let context = secret_source_context(&decisions, Some(self.repo.clone()));

        let loaded = match &config {
            Some(config) => load_known_values_checked(config, &context),
            None => Default::default(),
        };
        Loaded {
            #[cfg(unix)]
            declared_texts,
            values: loaded
                .values
                .iter()
                .map(|v| (v.value.clone(), v.introducing_scope.clone()))
                .collect(),
            refusal_ids: loaded.refusals().map(|r| r.id).collect(),
        }
    }

    /// Record consent for one exact `(source text, introducing scope)` pair, the
    /// way an interactive approval would.
    #[cfg(unix)]
    fn record_consent(&self, source_text: &str, scope: &str) {
        self.runtime().block_on(async {
            let db = self.open_db().await;
            HookConsentStore::new(db.pool())
                .record_consent(secret_source_consent_hook_key(), source_text, scope)
                .await
                .expect("record consent");
        });
    }

    /// The read-only consent state of one source, straight from the store.
    #[cfg(unix)]
    fn recorded_consent_for(&self, source: &DeclaredSecretSource) -> SourceConsent {
        self.runtime().block_on(async {
            let db = self.open_db().await;
            recorded_consent(&HookConsentStore::new(db.pool()), source)
                .await
                .expect("consent lookup")
        })
    }

    #[cfg(unix)]
    fn runtime(&self) -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    #[cfg(unix)]
    async fn open_db(&self) -> Database {
        Database::open(
            &format!("sqlite:{}", self.db_path.display()),
            &Default::default(),
        )
        .await
        .expect("open consent db")
    }
}

/// What one production resolution + load produced.
struct Loaded {
    /// Source texts that survived the consent gate, in `$NAME` rendering for env
    /// sources — i.e. exactly what becomes `AH_SHIELD_FROM`/`AH_SHIELD_ENV`.
    #[cfg(unix)]
    declared_texts: Vec<String>,
    /// `(secret value, introducing scope)` for every value the loader loaded.
    values: Vec<(String, Option<String>)>,
    /// Open-time refusal ids.
    refusal_ids: Vec<&'static str>,
}

impl Loaded {
    #[cfg(unix)]
    fn declares(&self, text: &str) -> bool {
        self.declared_texts.iter().any(|t| t == text)
    }
    #[cfg(unix)]
    fn scope_of_value_containing(&self, needle: &str) -> Option<Option<String>> {
        self.values
            .iter()
            .find(|(v, _)| v.contains(needle))
            .map(|(_, scope)| scope.clone())
    }
    fn loaded_value_containing(&self, needle: &str) -> bool {
        self.values.iter().any(|(v, _)| v.contains(needle))
    }
}

/// Write the home-anchored key material `~/.ssh/<name>` the declaration points
/// at, so "not loaded" is never satisfied by "the file does not exist".
fn write_host_key(ah_home: &Path, name: &str, sentinel: &str) {
    let path = ah_home.join(".ssh").join(name);
    std::fs::write(
        &path,
        format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{sentinel}\n-----END OPENSSH PRIVATE KEY-----\n"
        ),
    )
    .expect("write host key");
}

/// The user config for the named test: ONE home-anchored source (the one under
/// test) and ONE workspace-relative source (the positive control), in the same
/// scope, in the same table. Two rows differing in exactly one variable — the
/// shape — so the verdicts below are about the shape and not about the scope, the
/// mode, or the act of declaring a secret.
#[cfg(unix)]
fn user_config(home_anchored: &str) -> String {
    format!(
        r#"
[secret-shielding]
mode = "on"

[[secret-shielding.secrets]]
from-files = ["{home_anchored}", "ws.env"]
min-length = 8
"#
    )
}

/// **The milestone's named verification test.**
///
/// From `platform/specs/Third-Party-Web-Integration.part3-M16-M20a.milestones.org` §M20 "a USER-scope"
/// (M17 residual 5, carried in M20's own blocks): *"a USER-scope
/// `[[secret-shielding.secrets]] from-files = ["~/.ssh/id_rsa"]` is not loaded
/// until consent is recorded, and the loaded source carries the introducing scope
/// as its provenance audit field. Three fixtures, because "needs consent" has
/// three outcomes and only the middle one is new: with no consent recorded the
/// source is NOT loaded (and the session either refuses or proceeds without it --
/// assert which); with consent recorded for that exact source it IS loaded; and
/// after the declaration CHANGES it is not loaded again until re-consented, so a
/// consent is bound to the source text rather than to the scope. The positive
/// control that keeps this from being "refuses every source": a
/// workspace-relative user-scope source loads with no consent at all, because
/// consent gates the SHAPE that leaves the workspace, not the act of declaring a
/// secret."*
///
/// **Which of refuse / proceed-without:** proceed-without. Asserted, not
/// described — every fixture below requires `resolve_effective_secret_shielding`
/// to return `Ok(Some(_))` and the workspace-relative sibling to keep loading,
/// which a refusing implementation cannot do. The reasoning is in
/// `ah_cli::secret_source_consent`'s module docs.
///
/// **Unix-only, because the fixture's isolation is.** It redirects `~` by setting
/// `HOME`, and the loader expands `~` with `shellexpand::tilde`, i.e.
/// `dirs::home_dir`. That reads `HOME` on unix. On Windows it reads the
/// `FOLDERID_Profile` known folder and ignores `HOME`, so there `~/.ssh/id_rsa`
/// would resolve to the invoking developer's REAL key, and fixture 2 would consent
/// to it and load it. The other helpers marked `cfg(unix)` here exist only for
/// this test.
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn t_a_trusted_scope_secret_source_outside_the_workspace_needs_consent() {
    let _env = env_snapshot::EnvSnapshot::take();
    let fixture = Fixture::new();
    write_host_key(&fixture.ah_home, "id_rsa", HOST_KEY_SENTINEL);
    write_host_key(&fixture.ah_home, "id_rsa_rotated", HOST_KEY_SENTINEL);
    std::fs::write(
        fixture.repo.join("ws.env"),
        format!("API_KEY={WORKSPACE_SENTINEL}\n"),
    )
    .expect("write workspace source");
    fixture.write_user_config(&user_config(HOME_ANCHORED_SOURCE));

    // The production read reaches both sources, with the user scope and the right
    // shape classes. Without this the fixtures below could all be passing because
    // the declaration never arrived.
    let result =
        ah_cli::config::load_config(Some(&fixture.repo_arg()), None, None).expect("config loads");
    let declared = declared_secret_sources(&result.provenance);
    let home = declared
        .iter()
        .find(|s| s.text == HOME_ANCHORED_SOURCE)
        .expect("the home-anchored source is declared");
    assert_eq!(home.scope_tag, "user", "{declared:?}");
    assert_eq!(home.scope_tier, ConfigScopeTier::Configured);
    assert_eq!(home.class, PathSourceClass::HomeAnchored);
    assert!(home.consent_required());
    let ws = declared.iter().find(|s| s.text == "ws.env").expect("the control is declared");
    assert_eq!(ws.class, PathSourceClass::WorkspaceRelative);
    assert!(!ws.consent_required(), "the control must need no consent");

    // ---------------------------------------------------------------------
    // FIXTURE 1 — no consent recorded: NOT loaded, and the session PROCEEDS.
    // ---------------------------------------------------------------------
    let first = fixture.resolve_and_load();
    assert!(
        !first.declares(HOME_ANCHORED_SOURCE),
        "an unconsented home-anchored source must not survive into the resolved \
         config (it would become AH_SHIELD_FROM): {:?}",
        first.declared_texts
    );
    assert!(
        !first.loaded_value_containing(HOST_KEY_SENTINEL),
        "the host key must not be in the loaded value set"
    );

    // THE POSITIVE CONTROL, in the same resolution: the workspace-relative source
    // from the SAME user scope loads with no consent at all. This is what
    // distinguishes a consent gate from a binary that drops every source, and it
    // is also the proof that "the session proceeds" — a refusing implementation
    // would have returned no config at all.
    assert!(
        first.declares("ws.env"),
        "the workspace-relative control must survive: {:?}",
        first.declared_texts
    );
    assert!(
        first.loaded_value_containing(WORKSPACE_SENTINEL),
        "the workspace-relative control must LOAD with no consent: {:?}",
        first.values
    );
    // …and it carries the introducing scope: the provenance audit field.
    assert_eq!(
        first.scope_of_value_containing(WORKSPACE_SENTINEL),
        Some(Some("user".to_string()))
    );

    // ---------------------------------------------------------------------
    // FIXTURE 2 — consent recorded for THAT EXACT source: it IS loaded.
    // ---------------------------------------------------------------------
    fixture.record_consent(HOME_ANCHORED_SOURCE, "user");
    let second = fixture.resolve_and_load();
    assert!(
        second.declares(HOME_ANCHORED_SOURCE),
        "a consented source must survive: {:?}",
        second.declared_texts
    );
    assert!(
        second.loaded_value_containing(HOST_KEY_SENTINEL),
        "a consented source must LOAD: {:?}",
        second.refusal_ids
    );
    // The provenance audit field on the loaded value names the introducing scope.
    assert_eq!(
        second.scope_of_value_containing(HOST_KEY_SENTINEL),
        Some(Some("user".to_string())),
        "the loaded source must carry the introducing scope as its audit field"
    );
    // The control is unchanged, so fixture 2 is not "now everything loads for an
    // unrelated reason".
    assert!(second.loaded_value_containing(WORKSPACE_SENTINEL));

    // ---------------------------------------------------------------------
    // FIXTURE 3 — the DECLARATION CHANGES: not loaded again until re-consented.
    // Consent is bound to the source TEXT, not to the scope.
    // ---------------------------------------------------------------------
    fixture.write_user_config(&user_config(HOME_ANCHORED_SOURCE_V2));
    let third = fixture.resolve_and_load();
    assert!(
        !third.declares(HOME_ANCHORED_SOURCE_V2),
        "a CHANGED declaration is not covered by the old consent: {:?}",
        third.declared_texts
    );
    assert!(
        !third.loaded_value_containing(HOST_KEY_SENTINEL),
        "the rotated key must not load on the old consent"
    );
    // The consent for the OLD text is still on record — so the refusal above is
    // about the text having changed and not about the record having been lost.
    let old = DeclaredSecretSource {
        text: HOME_ANCHORED_SOURCE.to_string(),
        scope_tag: "user".to_string(),
        scope_tier: ConfigScopeTier::Configured,
        class: PathSourceClass::HomeAnchored,
    };
    assert_eq!(
        fixture.recorded_consent_for(&old),
        SourceConsent::Granted,
        "the original consent record must still be there"
    );
    // …and the NEW text is Missing from the same store in the same breath: one
    // variable changed (the text), opposite verdicts, which is the whole claim
    // "consent binds to the source TEXT".
    assert_eq!(
        fixture.recorded_consent_for(&DeclaredSecretSource {
            text: HOME_ANCHORED_SOURCE_V2.to_string(),
            ..old.clone()
        }),
        SourceConsent::Missing
    );
    // And the control still loads under the changed declaration.
    assert!(third.loaded_value_containing(WORKSPACE_SENTINEL));

    // RE-CONSENT: one variable changed (a record for the new text), and the new
    // declaration loads. Without this row "not loaded again" would be satisfied by
    // a gate that can never be satisfied twice.
    fixture.record_consent(HOME_ANCHORED_SOURCE_V2, "user");
    let fourth = fixture.resolve_and_load();
    assert!(
        fourth.declares(HOME_ANCHORED_SOURCE_V2),
        "{:?}",
        fourth.declared_texts
    );
    assert!(
        fourth.loaded_value_containing(HOST_KEY_SENTINEL),
        "the re-consented declaration must load: {:?}",
        fourth.refusal_ids
    );
    assert_eq!(
        fourth.scope_of_value_containing(HOST_KEY_SENTINEL),
        Some(Some("user".to_string()))
    );
}

/// **The open-time half of the source check, through the production path.**
///
/// `crates/ah-config-types/src/policy_floor.rs` declares the filesystem half out
/// of scope for config time because *"a config-time `realpath` is a TOCTOU
/// window, not a check"*, and `specs/Configuration.md` §"Trust-tiered
/// secret-shielding sources" says where it belongs instead: *"Each source path is
/// canonicalized (`realpath`) and re-checked to be non-symlink and inside the
/// workspace **at open time**, not just at config-load time, to close a
/// TOCTOU/symlink-race where a repo swaps a workspace-relative path for a symlink
/// to `~/.ssh/id_rsa` between validation and read. Reads enforce a per-file
/// **size cap**…"*
///
/// The swap is actually performed here, after the configuration has been loaded
/// and classified and before the loader opens anything.
#[test]
#[serial_test::serial(env)]
fn t_secret_sources_are_re_checked_at_open_time() {
    let _env = env_snapshot::EnvSnapshot::take();
    let fixture = Fixture::new();
    write_host_key(&fixture.ah_home, "id_rsa", HOST_KEY_SENTINEL);
    let swapped = fixture.repo.join("ws.env");
    std::fs::write(&swapped, format!("API_KEY={WORKSPACE_SENTINEL}\n")).expect("write source");
    fixture.write_user_config(
        r#"
[secret-shielding]
mode = "on"

[[secret-shielding.secrets]]
from-files = ["ws.env"]
min-length = 8
"#,
    );

    // CONFIG TIME: the declaration is workspace-relative, i.e. the half decidable
    // from the text says yes — and it must, or the open-time check below would be
    // proving nothing.
    let result =
        ah_cli::config::load_config(Some(&fixture.repo_arg()), None, None).expect("config loads");
    let declared = declared_secret_sources(&result.provenance);
    let source = declared.iter().find(|s| s.text == "ws.env").expect("declared");
    assert_eq!(source.class, PathSourceClass::WorkspaceRelative);
    assert!(!source.consent_required());

    // CONTROL: the benign file loads. "It refused" below means nothing without it.
    let before = fixture.resolve_and_load();
    assert!(
        before.loaded_value_containing(WORKSPACE_SENTINEL),
        "{:?}",
        before.values
    );
    assert!(before.refusal_ids.is_empty(), "{:?}", before.refusal_ids);

    // THE SWAP — the exact move the spec names, performed between validation and
    // read: the workspace-relative path becomes a symlink to the host key.
    std::fs::remove_file(&swapped).expect("remove");
    #[cfg(unix)]
    std::os::unix::fs::symlink(fixture.ah_home.join(".ssh").join("id_rsa"), &swapped)
        .expect("symlink");
    #[cfg(windows)]
    std::fs::write(&swapped, "").expect("windows has no symlink fixture here");

    let after = fixture.resolve_and_load();
    #[cfg(unix)]
    {
        assert!(
            after.refusal_ids.contains(&SECRET_SOURCE_SYMLINK),
            "the swapped symlink must be refused at open time: {:?}",
            after.refusal_ids
        );
        assert!(
            !after.loaded_value_containing(HOST_KEY_SENTINEL),
            "the host key must never reach the loaded value set: {:?}",
            after.values
        );
        // One refusal arm, not all of them: a reporter that emitted every id would
        // satisfy the assertion above for the wrong reason.
        assert!(!after.refusal_ids.contains(&SECRET_SOURCE_OVER_SIZE_CAP));
        assert!(!after.refusal_ids.contains(&SECRET_SOURCE_OUTSIDE_WORKSPACE));
    }
    #[cfg(windows)]
    let _ = &after;

    // THE SIZE CAP, through the same production path: AT the bound and exactly ONE
    // past it, both assembled from the constant.
    for (bytes, expect_loaded) in [
        (MAX_SECRET_SOURCE_FILE_BYTES, true),
        (MAX_SECRET_SOURCE_FILE_BYTES + 1, false),
    ] {
        let capped = Fixture::new();
        let body = {
            // A dotenv line whose VALUE is padded to make the file exactly
            // `bytes` long, so the loaded value is identifiable.
            let prefix = format!("API_KEY={WORKSPACE_SENTINEL}");
            let pad = bytes as usize - prefix.len();
            format!("{prefix}{}", "x".repeat(pad))
        };
        std::fs::write(capped.repo.join("ws.env"), &body).expect("write capped source");
        assert_eq!(
            std::fs::metadata(capped.repo.join("ws.env")).unwrap().len(),
            bytes,
            "the fixture must sit exactly on the bound"
        );
        capped.write_user_config(
            r#"
[secret-shielding]
mode = "on"

[[secret-shielding.secrets]]
from-files = ["ws.env"]
min-length = 8
"#,
        );
        let loaded = capped.resolve_and_load();
        assert_eq!(
            loaded.loaded_value_containing(WORKSPACE_SENTINEL),
            expect_loaded,
            "{bytes} bytes (cap is {MAX_SECRET_SOURCE_FILE_BYTES}): {:?}",
            loaded.refusal_ids
        );
        assert_eq!(
            loaded.refusal_ids.contains(&SECRET_SOURCE_OVER_SIZE_CAP),
            !expect_loaded,
            "{bytes} bytes: {:?}",
            loaded.refusal_ids
        );
    }
}

/// **Consent is bound to the exact source text and the exact scope tag.**
///
/// The campaign standard for an identity comparison: fixtures for an **extension**
/// (expected + suffix, with and without a separator boundary), a **proper
/// prefix**, the **empty string**, and a **case variant** — with the case
/// decision made deliberately rather than inherited.
///
/// **The case variant is REFUSED.** `hash_command_text` is a SHA-256 of the bytes,
/// so case-insensitivity would have to be added on purpose, and adding it would be
/// wrong: on the platforms this gate protects, `~/.ssh/ID_RSA` and
/// `~/.ssh/id_rsa` are *different files*, so a consent that folded case would
/// consent to a file the user never saw. The same argument decides the scope tag:
/// `USER` is not the tag `Scope::policy_tag` produces, and accepting it would mean
/// accepting a scope spelling nothing in the system emits.
///
/// Uses an in-memory database and no environment at all — the identity under test
/// is the store's key, not the resolution path.
#[test]
#[serial_test::parallel(env)]
fn t_secret_source_consent_identity_is_exact() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let db = Database::open_in_memory().await.expect("in-memory db");
        let store = HookConsentStore::new(db.pool());

        let source = |text: &str, scope: &str| DeclaredSecretSource {
            text: text.to_string(),
            scope_tag: scope.to_string(),
            scope_tier: ConfigScopeTier::Configured,
            class: PathSourceClass::HomeAnchored,
        };

        // Consent is recorded for exactly one (text, scope) pair.
        store
            .record_consent(
                secret_source_consent_hook_key(),
                HOME_ANCHORED_SOURCE,
                "user",
            )
            .await
            .expect("record");

        // THE POSITIVE CONTROL for this whole sweep: the exact pair is Granted.
        assert_eq!(
            recorded_consent(&store, &source(HOME_ANCHORED_SOURCE, "user")).await.unwrap(),
            SourceConsent::Granted
        );

        // Every near-miss on the TEXT is Missing.
        let text_misses = [
            // extension, no separator boundary
            ("~/.ssh/id_rsa_backup", "expected + suffix"),
            // extension, WITH a separator boundary
            ("~/.ssh/id_rsa/inner", "expected + separator + suffix"),
            // proper prefix
            ("~/.ssh/id_rs", "proper prefix"),
            // the empty string
            ("", "empty"),
            // case variant — refused, deliberately
            ("~/.SSH/ID_RSA", "case variant"),
            // a leading separator-ish difference that normalizes to the same file
            // on a POSIX host but is a different TEXT, which is the identity the
            // store compares.
            ("~//.ssh/id_rsa", "doubled separator"),
            ("~/./.ssh/id_rsa", "dot component"),
        ];
        for (text, why) in text_misses {
            assert_eq!(
                recorded_consent(&store, &source(text, "user")).await.unwrap(),
                SourceConsent::Missing,
                "{why}: {text:?} must not match the consented text"
            );
        }

        // …and every near-miss on the SCOPE TAG is Missing, with the same five
        // shapes, because the scope tag is a second identity comparison.
        let scope_misses = [
            ("user-extra", "expected + suffix"),
            ("user/extra", "expected + separator + suffix"),
            ("use", "proper prefix"),
            ("", "empty"),
            ("USER", "case variant"),
        ];
        for (scope, why) in scope_misses {
            assert_eq!(
                recorded_consent(&store, &source(HOME_ANCHORED_SOURCE, scope)).await.unwrap(),
                SourceConsent::Missing,
                "{why}: scope {scope:?} must not match"
            );
        }

        // A consent-exempt SHAPE is NotRequired whatever the text or scope says,
        // which is the third verdict and must not be confused with Granted.
        let workspace_relative = DeclaredSecretSource {
            text: "ws.env".to_string(),
            scope_tag: "user".to_string(),
            scope_tier: ConfigScopeTier::Configured,
            class: PathSourceClass::WorkspaceRelative,
        };
        assert_eq!(
            recorded_consent(&store, &workspace_relative).await.unwrap(),
            SourceConsent::NotRequired
        );
        // …and the audit map still attributes it, because NotRequired loads.
        let context = secret_source_context(
            &[ah_cli::secret_source_consent::SecretSourceDecision {
                source: workspace_relative,
                consent: SourceConsent::NotRequired,
            }],
            None,
        );
        assert_eq!(
            context.introducing_scopes.get("ws.env").map(String::as_str),
            Some("user")
        );
        assert_eq!(context.workspace_root, None);

        // The exempt-set identity used by the `--shield-from` carve-out is the
        // same comparison, so it gets the same treatment: a near-miss is not
        // exempt.
        let exempt: HashSet<String> = [HOME_ANCHORED_SOURCE.to_string()].into_iter().collect();
        assert!(exempt.contains(HOME_ANCHORED_SOURCE));
        assert!(!exempt.contains("~/.ssh/id_rsa_backup"));
        assert!(!exempt.contains("~/.SSH/ID_RSA"));
    });
}
