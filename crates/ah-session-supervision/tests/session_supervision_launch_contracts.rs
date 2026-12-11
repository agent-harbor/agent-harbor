// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launch contracts of Agent Session Supervision
//! (`specs/Agent-Session-Supervision.md` SS-1, §3.1 rules 4, 7 and 8, SS-2
//! for the release of a development obligation, and SS-7 for the identity of
//! the runtime that starts the agent), exercised through the public
//! coordinator and runtime resolver:
//!
//! - a launch that allocates its own workspace commits its obligation, with a
//!   provisional capsule naming the branch it will own, before the workspace
//!   exists, and the final capsule naming the realized workspace replaces the
//!   provisional one once (SS-1, §3.1 rule 7);
//! - a development/source obligation owns no activation pin, so its release
//!   releases nothing, and only once the obligation is terminal (SS-2);
//! - a parent launcher that delegates its final spawn hands the child a token
//!   that adopts the launch for the session it was delegated for, under the
//!   spawn effect of the launch fence the parent consumed (§3.1 rule 4);
//! - the payload a launch pins is the runtime the launching process loaded: an
//!   immutable package root is bound as itself, a foreign directory that only
//!   carries a store version's name is refused, and a blank version variable
//!   never names the payload version (§3.1 rule 8);
//! - the identity a launch records for the runtime executable that starts the
//!   agent is the SHA-256 of all of that file's bytes (SS-7, §3.1 rule 8).
//!
//! Real boundaries: the obligation ledger is the production SQLite schema (in
//! memory, with its capsule-immutability trigger), the activation store is a
//! real store in a temporary directory, and the resolver reads the process
//! environment and hashes a real file. Not real, and why: no agent is spawned
//! (the ledger rows are what the contracts promise), and the development
//! capsule records a fixed executable digest (the ledger checks its form and
//! that it equals the runtime artifact identity; it never reads the file).
//!
//! Each test names the cargo-mutants mutants of `ah-session-supervision` it
//! was written to kill, which the earlier tests of the crate let survive.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ah_activation_store::{ActivationStore, VersionId};
use ah_domain_types::{
    AgentSoftware, AhrImportMode, AuthorizedTerminalAcceptance, DesiredProgress, Initiator,
    InitiatorKind, ObservedExecution, SessionObligationState, TerminalAction, TerminalActionKind,
    TerminalTransitionEvidence,
};
use ah_local_db::{
    ActivationPayloadIdentity, ActivationPayloadSource, Database, LaunchModelSelection,
    NativeSessionIdentities, NewSessionObligation, PayloadPinState, RuntimePayloadClassification,
    SessionObligationStore, StartPhase, TenantContext,
};
use ah_session_supervision::{
    CanonicalLaunchIntent, CanonicalLaunchPolicyInputs, ManagedLaunchCoordinator,
    PreparedLaunchAttestation, ResolvedManagedRuntime, WORKSPACE_BINDING_SETTING, WORKSPACE_BOUND,
    WORKSPACE_BRANCH_SETTING, WORKSPACE_PROVISIONAL, capsule_is_provisional,
    environment_key_allowlist, resolve_managed_runtime_for_executable, workspace_branch_id,
};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

/// The executable digest a development capsule records. The ledger checks its
/// `sha256:<64 hex>` form and that it equals the runtime artifact identity.
const DEVELOPMENT_EXECUTABLE_DIGEST: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// The capability a provisional capsule records: nothing was probed, because
/// the binary is probed in the environment of the workspace (§3.1 rule 7).
const UNPROBED_REVISION: &str = "recovery-unprobed";
const UNPROBED_CONSTRAINT: &str = "unprobed";
/// The capability the final capsule records once the probe ran.
const PROBED_REVISION: &str = "recovery-r1";
const PROBED_CONSTRAINT: &str = "=fixture";
/// The payload component the resolver names.
const RUNTIME_COMPONENT: &str = "ah-runtime";
/// The channel of the immutable package root (not `nix`, which would also
/// need a GC root).
const PACKAGE_CHANNEL: &str = "package";
/// The last component of an immutable package root, as a package manager
/// names one: it is a valid activation-store version id, so only a whole-path
/// comparison tells the root apart from the store's version of that name.
const PACKAGE_ROOT_NAME: &str = "agent-harbor-runtime-1.4.2";

/// Every variable the runtime resolver reads: the installed-runtime markers
/// and the daemon payload fingerprint it accepts as a version.
const RUNTIME_VARIABLES: &[&str] = &[
    "AH_ACTIVATION_STORE",
    "AH_RUNTIME_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_RUNTIME_GC_ROOT",
    "AH_RUNTIME_VERSION",
    "AH_DAEMON_PAYLOAD_VERSION",
    "AH_RUNNER_VERSION",
];

/// Serializes the tests of this binary. The runtime tests change the process
/// environment, and nothing may read it meanwhile (SQLite reads it from C).
fn environment_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// The resolver's variables, cleared for one test and restored when dropped.
/// It lives only while its test holds [`environment_lock`].
struct RuntimeEnvironment(Vec<(&'static str, Option<OsString>)>);

impl RuntimeEnvironment {
    fn clear() -> Self {
        let previous =
            RUNTIME_VARIABLES.iter().map(|name| (*name, std::env::var_os(name))).collect();
        for name in RUNTIME_VARIABLES {
            // SAFETY: every test of this binary holds `environment_lock`
            // while the environment is changed, and restores it before
            // releasing the lock.
            unsafe { std::env::remove_var(name) };
        }
        Self(previous)
    }

    fn set(&self, name: &'static str, value: impl AsRef<OsStr>) {
        assert!(
            self.0.iter().any(|(saved, _)| *saved == name),
            "{name} is not restored by this guard"
        );
        // SAFETY: see `RuntimeEnvironment::clear`.
        unsafe { std::env::set_var(name, value) };
    }
}

impl Drop for RuntimeEnvironment {
    fn drop(&mut self) {
        for (name, previous) in self.0.drain(..) {
            // SAFETY: see `RuntimeEnvironment::clear`.
            unsafe {
                match previous {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

/// The unique log of one test run, under
/// `target/test-logs/ah-session-supervision/launch-contracts/`; every failure
/// names it.
struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/launch-contracts");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }
}

/// Absolute paths a launch names, under one temporary directory: the
/// development executable, the source directory a workspace is derived from,
/// and the workspaces the allocator realizes.
struct LaunchPaths {
    directory: tempfile::TempDir,
    executable: PathBuf,
    source: PathBuf,
}

impl LaunchPaths {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir().context("create the launch directory")?;
        let executable = directory.path().join("bin").join("ah");
        let source = directory.path().join("source");
        Ok(Self {
            directory,
            executable,
            source,
        })
    }

    fn workspace(&self, branch: &str) -> PathBuf {
        self.directory.path().join("workspaces").join(branch)
    }
}

/// A development/source launch of Codex's native CLI whose capability was
/// probed: the runtime is the executable at `executable` and owns no
/// activation payload.
fn development_intent(
    session_id: &str,
    executable: &Path,
    working_directory: &Path,
    arguments: &[&str],
) -> CanonicalLaunchIntent {
    CanonicalLaunchIntent {
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: None,
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:launch-contracts".to_string(),
        agent_software: AgentSoftware::Codex,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: PROBED_CONSTRAINT.to_string(),
        capability_revision: PROBED_REVISION.to_string(),
        executable_identity: DEVELOPMENT_EXECUTABLE_DIGEST.to_string(),
        working_directory: working_directory.to_string_lossy().into_owned(),
        arguments: arguments.iter().map(|argument| (*argument).to_string()).collect(),
        policy_settings: BTreeMap::new(),
        environment_key_allowlist: environment_key_allowlist(["PATH"]),
        credential_references: Vec::new(),
        policies: CanonicalLaunchPolicyInputs {
            sandbox: serde_json::json!({"mode": "development"}),
            approval: serde_json::json!({"mode": "ask"}),
            tools: serde_json::json!([]),
            network: serde_json::json!({"mode": "configured"}),
            filesystem: serde_json::json!({"workspace": "branch"}),
            secrets: serde_json::json!({"referencesOnly": true}),
            resources: serde_json::json!({"executor": "local"}),
        },
        model: LaunchModelSelection::AgentDefault,
        provider_account_reference: None,
        import_mode: AhrImportMode::Native,
        context_policy: "fresh-start".to_string(),
        workspace_provider: "git-worktree".to_string(),
        runtime_payload: RuntimePayloadClassification::DevelopmentSource {
            executable_path: executable.to_string_lossy().into_owned(),
            artifact_identity: DEVELOPMENT_EXECUTABLE_DIGEST.to_string(),
        },
        activation_payloads: Vec::new(),
        native_identities: NativeSessionIdentities::default(),
    }
}

/// The capsule committed before the workspace exists (§3.1 rule 7): no
/// arguments, the source directory as working directory, the branch derived
/// from the session as branch and owner, and nothing probed.
fn provisional_intent(session_id: &str, executable: &Path, source: &Path) -> CanonicalLaunchIntent {
    let mut intent = development_intent(session_id, executable, source, &[]);
    intent.capability_revision = UNPROBED_REVISION.to_string();
    intent.agent_version_constraint = UNPROBED_CONSTRAINT.to_string();
    intent.with_workspace_branch(&workspace_branch_id(session_id), WORKSPACE_PROVISIONAL)
}

/// The final capsule: the realized workspace and the complete command.
fn bound_intent(
    session_id: &str,
    executable: &Path,
    workspace: &Path,
    arguments: &[&str],
) -> CanonicalLaunchIntent {
    development_intent(session_id, executable, workspace, arguments)
        .with_workspace_branch(&workspace_branch_id(session_id), WORKSPACE_BOUND)
}

/// The command an adapter prepares again, independently of the capsule,
/// immediately before its spawn (§3.1 rule 4).
fn prepared(working_directory: &Path, arguments: &[&str]) -> PreparedLaunchAttestation {
    PreparedLaunchAttestation {
        executable_identity: DEVELOPMENT_EXECUTABLE_DIGEST.to_string(),
        working_directory: working_directory.to_string_lossy().into_owned(),
        arguments: arguments.iter().map(|argument| (*argument).to_string()).collect(),
        activation_payloads: Vec::new(),
    }
}

/// A fresh obligation ledger with the production schema.
async fn ledger() -> Result<Database> {
    Database::open_in_memory().await.context("open the SQLite obligation ledger")
}

/// Asserts that `admission` is refused as a workspace intent and that nothing
/// was committed for its session.
async fn assert_intent_refused(
    coordinator: &ManagedLaunchCoordinator<'_>,
    obligations: &SessionObligationStore,
    log: &TestLog,
    case: &str,
    admission: &NewSessionObligation,
) -> Result<()> {
    match coordinator.admit_workspace_intent(admission).await {
        Ok(stored) => bail!("{case}: admitted as a workspace intent: {stored:?}"),
        Err(error) => log.record(format!("{case}: refused: {error:#}")),
    }
    ensure!(
        obligations.get(&admission.session_id).await?.is_none(),
        "{case}: a refused workspace intent committed an obligation"
    );
    Ok(())
}

/// The state an authorized cancel commits (SS-2 item 2).
fn cancelled(session_id: &str, execution_epoch: u64) -> Result<SessionObligationState> {
    let mut state = SessionObligationState::new(
        session_id,
        execution_epoch,
        DesiredProgress::Progressing,
        ObservedExecution::Absent,
    )?;
    let authorization_id = format!("authorization:{session_id}:cancel");
    state.transition_desired_progress(
        DesiredProgress::Terminal,
        Some(TerminalTransitionEvidence::AuthorizedAction {
            acceptance: AuthorizedTerminalAcceptance {
                ah_session_id: session_id.to_string(),
                accepted_execution_epoch: execution_epoch,
                action: TerminalAction {
                    kind: TerminalActionKind::Cancel,
                    action_id: format!("action:{session_id}:cancel"),
                    authorization_id: authorization_id.clone(),
                    initiator: Initiator {
                        kind: InitiatorKind::Developer,
                        principal_id: "developer:test".to_string(),
                        session_id: Some(session_id.to_string()),
                        granted_scope: "session.cancel".to_string(),
                        request_channel: "rest".to_string(),
                        causation_event_id: format!("event:{session_id}:cancel"),
                    },
                    source_execution_fenced: true,
                },
                authorization_acceptance_id: format!("authorization-acceptance:{session_id}"),
                accepted_authorization_id: authorization_id,
                authorization_confirmed: true,
                durable_acceptance_event_id: format!("event:{session_id}:authorized-terminal"),
                staleness_decision_id: format!("staleness:{session_id}:authorized-terminal"),
                no_newer_claim_or_input: true,
                publisher_fencing_decision_id: format!("publisher-fence:{session_id}"),
                all_publishers_fenced_or_absent: true,
            },
        }),
    )?;
    Ok(state)
}

/// SS-1 and §3.1 rule 7: a launch that allocates its own workspace commits
/// its obligation before the workspace exists, with a provisional capsule
/// naming the branch derived from the session (`branch-<uuid>`, the same for
/// every retry and distinct across sessions) as both branch and owner; the
/// commit is idempotent; the final capsule naming the realized workspace and
/// the command then replaces it once, keeping the obligation, its
/// start-effect root and its branch, and only then are the allocation and
/// launch fences issued. A late replay of the intent does not undo the swap.
///
/// Kills:
/// - `canonical_launch.rs:94:5`: replace `workspace_branch_id -> String` with
///   `"xyzzy".into()` (every session names one branch, not `branch-<uuid>`);
/// - `canonical_launch.rs:107:9`: replace `==` with `!=` in
///   `capsule_is_provisional` (the provisional intent is refused, and so is
///   the bound capsule as the final one);
/// - `launch.rs:225:37`: replace `!=` with `==` in
///   `ManagedLaunchCoordinator::admit_workspace_intent` (an intent whose
///   owner is its branch, the only well-formed one, is refused).
#[tokio::test]
async fn test_session_supervision_workspace_intent_is_committed_then_bound_once() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_workspace_intent_is_committed_then_bound_once");
    let _serialized = environment_lock().lock().await;
    let result: Result<()> = async {
        let paths = LaunchPaths::new()?;
        let database = ledger().await?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let coordinator = ManagedLaunchCoordinator::for_development(&obligations);
        let session_id = "workspace-intent-session";

        // The branch is derived from the session alone, so a retry names the
        // same one, and it has the shape `ah branch create` mints
        // (`branch-<uuid>`), which a substrate name can embed.
        let branch = workspace_branch_id(session_id);
        log.record(format!("workspace branch: {branch}"));
        ensure!(
            branch
                .strip_prefix("branch-")
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
            "the workspace branch is `branch-<uuid>`: {branch}"
        );
        ensure!(
            branch
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
            "the workspace branch is embeddable in a substrate name: {branch}"
        );
        ensure!(
            branch == workspace_branch_id(session_id)
                && branch != workspace_branch_id("another-session"),
            "the workspace branch is derived from the session id: {branch}"
        );

        let provisional =
            provisional_intent(session_id, &paths.executable, &paths.source).build()?;
        ensure!(
            capsule_is_provisional(&provisional.launch_capsule),
            "a capsule committed before its workspace exists is provisional"
        );
        let admitted = coordinator
            .admit_workspace_intent(&provisional)
            .await
            .context("commit the workspace intent before the allocation")?;
        log.record(format!(
            "intent: obligation={} branch={:?} owner={:?} phase={:?}",
            admitted.obligation_id, admitted.branch_id, admitted.owner_id, admitted.start_phase
        ));
        ensure!(
            admitted.branch_id.as_deref() == Some(branch.as_str())
                && admitted.owner_id.as_deref() == Some(branch.as_str()),
            "the intent names its branch as branch and owner"
        );
        ensure!(
            admitted.start_phase == StartPhase::Planned
                && admitted.allocation_fence.is_none()
                && admitted.launch_fence.is_none(),
            "nothing is allocated for a workspace intent"
        );
        ensure!(
            admitted.launch_capsule.as_ref() == Some(&provisional.launch_capsule),
            "the provisional capsule is what the ledger holds"
        );
        let replayed = coordinator
            .admit_workspace_intent(&provisional)
            .await
            .context("replay the workspace intent")?;
        ensure!(
            replayed == admitted,
            "a replayed intent returns the stored obligation"
        );

        // The allocator returned: the final capsule names the workspace and
        // the command, for the obligation already admitted.
        let workspace = paths.workspace(&branch);
        let arguments = ["codex", "--model", "fixture"];
        let start_effect_root = admitted
            .start_effect_root_id
            .as_deref()
            .context("the intent has a start-effect root")?;
        let bound = bound_intent(session_id, &paths.executable, &workspace, &arguments)
            .build_for_existing(&admitted.obligation_id, start_effect_root)?;
        ensure!(
            !capsule_is_provisional(&bound.launch_capsule),
            "the final capsule is bound to its workspace"
        );
        let _attested = coordinator
            .admit_local_launch_bound(
                &provisional.launch_capsule.revision,
                bound.clone(),
                &[],
                &prepared(&workspace, &arguments),
                "executor:local",
            )
            .await
            .context("bind the final capsule, allocate and attest the command")?;

        let row = obligations.get(session_id).await?.context("the bound obligation")?;
        log.record(format!(
            "bound: obligation={} capsule={:?} phase={:?}",
            row.obligation_id,
            row.launch_capsule.as_ref().map(|capsule| &capsule.revision),
            row.start_phase
        ));
        ensure!(
            row.obligation_id == admitted.obligation_id
                && row.start_effect_root_id == admitted.start_effect_root_id,
            "the final capsule continues the admitted obligation, not a second one"
        );
        ensure!(
            row.branch_id == admitted.branch_id && row.owner_id == admitted.owner_id,
            "the bound obligation keeps naming its branch"
        );
        ensure!(
            row.launch_capsule.as_ref() == Some(&bound.launch_capsule),
            "the final capsule replaced the provisional one"
        );
        ensure!(
            row.capability_revision.as_deref() == Some(PROBED_REVISION)
                && row.agent_version_constraint.as_deref() == Some(PROBED_CONSTRAINT),
            "the probed capability replaced the unprobed one"
        );
        let settings = &bound.launch_capsule.policy_settings;
        ensure!(
            settings.get(WORKSPACE_BINDING_SETTING).map(String::as_str) == Some(WORKSPACE_BOUND)
                && settings.get(WORKSPACE_BRANCH_SETTING) == Some(&branch),
            "the final capsule is bound to the branch: {settings:?}"
        );
        let fence =
            row.launch_fence.as_ref().context("the attested launch holds a launch fence")?;
        ensure!(
            row.start_phase == StartPhase::Launching
                && fence.is_outstanding()
                && !fence.is_consumed(),
            "the bound launch is attested and not yet spawned"
        );

        // A late replay of the intent cannot restore the provisional capsule.
        ensure!(
            coordinator.admit_workspace_intent(&provisional).await.is_err(),
            "a replayed intent after the binding is refused"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// SS-1 and §3.1 rule 7: only a provisional capsule naming the branch it will
/// own, as both its branch and its owner, is a workspace intent, and a
/// provisional capsule never replaces one. Each refusal commits nothing, or
/// leaves the provisional capsule in place.
///
/// Kills:
/// - `launch.rs:225:37`: replace `!=` with `==` in
///   `ManagedLaunchCoordinator::admit_workspace_intent` (an intent whose owner
///   is not its branch is admitted);
/// - `canonical_launch.rs:107:9`: replace `==` with `!=` in
///   `capsule_is_provisional` (a bound capsule is admitted as an intent).
#[tokio::test]
async fn test_session_supervision_workspace_intent_refuses_malformed_intents() -> Result<()> {
    let log = TestLog::new("test_session_supervision_workspace_intent_refuses_malformed_intents");
    let _serialized = environment_lock().lock().await;
    let result: Result<()> = async {
        let paths = LaunchPaths::new()?;
        let database = ledger().await?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let coordinator = ManagedLaunchCoordinator::for_development(&obligations);

        // The owner is not the branch the workspace will be created as.
        let mut foreign_owner =
            provisional_intent("intent-foreign-owner", &paths.executable, &paths.source);
        foreign_owner.owner_id = Some("developer:test".to_string());
        let foreign_owner = foreign_owner.build()?;
        ensure!(
            capsule_is_provisional(&foreign_owner.launch_capsule),
            "fixture is provisional"
        );
        assert_intent_refused(
            &coordinator,
            &obligations,
            &log,
            "foreign owner",
            &foreign_owner,
        )
        .await?;

        // No branch is named at all.
        let mut unnamed = development_intent(
            "intent-without-branch",
            &paths.executable,
            &paths.source,
            &[],
        );
        unnamed.policy_settings.insert(
            WORKSPACE_BINDING_SETTING.to_string(),
            WORKSPACE_PROVISIONAL.to_string(),
        );
        let unnamed = unnamed.build()?;
        ensure!(
            capsule_is_provisional(&unnamed.launch_capsule),
            "fixture is provisional"
        );
        assert_intent_refused(&coordinator, &obligations, &log, "no branch", &unnamed).await?;

        // A bound capsule is no intent: its working directory is one a
        // process may be launched in.
        let session_id = "intent-already-bound";
        let workspace = paths.workspace(&workspace_branch_id(session_id));
        let bound = bound_intent(session_id, &paths.executable, &workspace, &["codex"]).build()?;
        assert_intent_refused(&coordinator, &obligations, &log, "bound capsule", &bound).await?;

        // A provisional capsule never replaces the provisional one.
        let session_id = "intent-provisional-final";
        let provisional =
            provisional_intent(session_id, &paths.executable, &paths.source).build()?;
        let admitted = coordinator.admit_workspace_intent(&provisional).await?;
        let start_effect_root = admitted
            .start_effect_root_id
            .as_deref()
            .context("the intent has a start-effect root")?;
        let elsewhere = paths.directory.path().join("other-source");
        let still_provisional = provisional_intent(session_id, &paths.executable, &elsewhere)
            .build_for_existing(&admitted.obligation_id, start_effect_root)?;
        match coordinator
            .admit_bound_launch(&provisional.launch_capsule.revision, still_provisional, &[])
            .await
        {
            Ok(_) => bail!("a provisional capsule was bound as the final one"),
            Err(error) => log.record(format!("provisional final capsule: refused: {error:#}")),
        }
        let row = obligations.get(session_id).await?.context("the admitted intent")?;
        ensure!(
            row.launch_capsule.as_ref() == Some(&provisional.launch_capsule)
                && row.start_phase == StartPhase::Planned,
            "a refused binding leaves the provisional capsule in place"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// SS-2, for a development/source runtime: its obligation owns no activation
/// pin, so a coordinator without an activation store releases nothing for it,
/// and only once the ledger holds the obligation terminal. An open
/// obligation is refused, so no caller mistakes it for a released one.
///
/// Kills `launch.rs:567:48`: replace `==` with `!=` in
/// `ManagedLaunchCoordinator::release_terminal_payloads` (an open development
/// obligation is released and a terminal one is refused).
#[tokio::test]
async fn test_session_supervision_development_release_waits_for_a_terminal_obligation() -> Result<()>
{
    let log = TestLog::new(
        "test_session_supervision_development_release_waits_for_a_terminal_obligation",
    );
    let _serialized = environment_lock().lock().await;
    let result: Result<()> = async {
        let paths = LaunchPaths::new()?;
        let database = ledger().await?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let coordinator = ManagedLaunchCoordinator::for_development(&obligations);
        let session_id = "development-release-session";
        let admission =
            development_intent(session_id, &paths.executable, &paths.source, &["codex"]).build()?;
        let _capability = coordinator
            .admit_launch(admission, &[])
            .await
            .context("admit the development launch")?;
        let open = obligations.get(session_id).await?.context("the admitted obligation")?;
        ensure!(
            open.payload_pin_state == PayloadPinState::NotRequired,
            "a development obligation owns no activation pin"
        );

        match coordinator.release_terminal_payloads(session_id).await {
            Ok(released) => bail!("an open development obligation was released ({released})"),
            Err(error) => log.record(format!("open obligation: refused: {error:#}")),
        }

        let terminal = cancelled(session_id, open.execution_epoch)?;
        ensure!(
            obligations.commit_terminal(&terminal, open.claim_epoch).await?,
            "the authorized cancel commits the obligation terminal"
        );
        let released = coordinator
            .release_terminal_payloads(session_id)
            .await
            .context("release the terminal development obligation")?;
        log.record(format!("terminal obligation: released {released}"));
        ensure!(
            released == 0,
            "a development obligation has no pin to release"
        );
        ensure!(
            coordinator.release_terminal_payloads(session_id).await? == 0,
            "the release is idempotent"
        );
        ensure!(
            coordinator.release_terminal_payloads("no-such-session").await.is_err(),
            "an unknown session has nothing that could be released"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// §3.1 rule 4, for a parent launcher that hands its final spawn to a child
/// entrypoint: the parent consumes the one-shot launch fence and passes the
/// child a bearer token; the child adopts it for the session it was
/// delegated for, and the adopted launch names that session and the spawn
/// effect of the fence the parent consumed, which its spawn then runs under.
///
/// Kills `launch.rs:92:9`: replace `DelegatedManagedLaunch::session_id -> &str`
/// with `"xyzzy"` (the adopted launch names another session). It also pins
/// `DelegatedManagedLaunch::spawn_effect_id` to the consumed fence's effect.
#[tokio::test]
async fn test_session_supervision_delegated_launch_names_its_session_and_effect() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_delegated_launch_names_its_session_and_effect");
    let _serialized = environment_lock().lock().await;
    let result: Result<()> = async {
        let paths = LaunchPaths::new()?;
        let database = ledger().await?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let coordinator = ManagedLaunchCoordinator::for_development(&obligations);
        let session_id = "delegated-launch-session";
        let arguments = ["codex", "--model", "fixture"];
        let admission =
            development_intent(session_id, &paths.executable, &paths.source, &arguments).build()?;
        let attested = coordinator
            .admit_local_launch(
                admission,
                &[],
                &prepared(&paths.source, &arguments),
                "executor:local",
            )
            .await
            .context("admit, allocate and attest the parent launch")?;
        let token = coordinator
            .run_attested_delegated_spawn(attested, |token| async move { Ok(token) })
            .await
            .context("consume the parent's fence and hand the child its token")?;

        let consumed = obligations.get(session_id).await?.context("the delegating obligation")?;
        let fence = consumed.launch_fence.as_ref().context("the parent's launch fence")?;
        ensure!(
            fence.is_consumed() && !fence.is_delegated(),
            "the parent consumed its fence and no child adopted it yet"
        );
        let expected_effect = fence.spawn_effect_id().to_string();
        log.record(format!(
            "parent fence consumed: spawn effect {expected_effect}"
        ));

        let delegated = coordinator
            .adopt_delegated_launch(session_id, &token)
            .await
            .context("the child adopts the delegated launch")?;
        log.record(format!(
            "adopted: session={} spawn effect={}",
            delegated.session_id(),
            delegated.spawn_effect_id()
        ));
        ensure!(
            delegated.session_id() == session_id,
            "the adopted launch names the session it was delegated for: {}",
            delegated.session_id()
        );
        ensure!(
            delegated.spawn_effect_id() == expected_effect,
            "the adopted launch names the spawn effect of the consumed fence: {}",
            delegated.spawn_effect_id()
        );
        let claimed = obligations.get(session_id).await?.context("the adopted obligation")?;
        ensure!(
            claimed.launch_fence.as_ref().is_some_and(|fence| fence.is_delegated()),
            "the adoption is recorded on the parent's fence"
        );
        let spawned_under = delegated.run(|effect| async move { Ok(effect) }).await?;
        ensure!(
            spawned_under == expected_effect,
            "the child's spawn runs under the parent's spawn effect: {spawned_under}"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// A launcher executable and an activation store under one temporary
/// directory, as an installed launch finds them.
struct RuntimeFixture {
    directory: tempfile::TempDir,
    executable: PathBuf,
    store_root: PathBuf,
    store: ActivationStore,
}

impl RuntimeFixture {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir().context("create the runtime directory")?;
        let executable = directory.path().join("bin").join("ah");
        std::fs::create_dir_all(directory.path().join("bin"))?;
        std::fs::write(&executable, b"launcher fixture\n")?;
        let store_root = directory.path().join("activation-store");
        let store = ActivationStore::open(&store_root)?;
        Ok(Self {
            directory,
            executable,
            store_root,
            store,
        })
    }

    /// An immutable package root outside the store (a Nix store path, say),
    /// made the store's current runtime.
    fn activate_package_root(&self, metadata: BTreeMap<String, String>) -> Result<PathBuf> {
        let root = self.directory.path().join("package-store").join(PACKAGE_ROOT_NAME);
        std::fs::create_dir_all(&root)?;
        self.store.activate_immutable_package_root(PACKAGE_CHANNEL, &root, metadata)?;
        Ok(root)
    }

    fn resolve(&self, session_id: &str) -> Result<ResolvedManagedRuntime> {
        resolve_managed_runtime_for_executable(
            session_id,
            RUNTIME_COMPONENT,
            self.executable.clone(),
        )
    }
}

fn package_payload(root: &Path, version: &str) -> ActivationPayloadIdentity {
    ActivationPayloadIdentity {
        component: RUNTIME_COMPONENT.to_string(),
        version: version.to_string(),
        root: root.to_string_lossy().into_owned(),
        source: ActivationPayloadSource::ImmutablePackageRoot {
            channel: PACKAGE_CHANNEL.to_string(),
            gc_root: None,
        },
    }
}

/// §3.1 rule 8: a process that loaded an immutable package root (its
/// `AH_RUNTIME_ROOT` is the store's current package root) pins that root,
/// under the version `AH_RUNTIME_VERSION` names. The root's name is a valid
/// activation-store version id, so the resolver must compare whole paths
/// before it takes the root for a store version.
///
/// Kills:
/// - `runtime.rs:287:11`: replace `==` with `!=` in `store_version_of_root`
///   (the package root is taken for the store version of its name, which is
///   not installed, and resolution fails);
/// - `runtime.rs:294:23`: delete `!` in `first_non_empty_environment` (the
///   non-blank version is skipped, and resolution fails for want of one).
#[tokio::test]
async fn test_session_supervision_runtime_binds_a_loaded_immutable_package_root() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_runtime_binds_a_loaded_immutable_package_root");
    let _serialized = environment_lock().lock().await;
    let environment = RuntimeEnvironment::clear();
    let result: Result<()> = async {
        ensure!(
            VersionId::new(PACKAGE_ROOT_NAME).is_ok(),
            "fixture: the package root's name must be a valid store version id"
        );
        let fixture = RuntimeFixture::new()?;
        let package_root = fixture.activate_package_root(BTreeMap::new())?;
        environment.set("AH_ACTIVATION_STORE", fixture.store_root.as_path());
        environment.set("AH_RUNTIME_ROOT", package_root.as_path());
        environment.set("AH_RUNTIME_VERSION", "1.4.2");

        let runtime = fixture.resolve("package-root-session")?;
        log.record(format!("payloads={:?}", runtime.payloads()));
        ensure!(
            runtime.store().is_some(),
            "an installed runtime pins through the store"
        );
        ensure!(
            *runtime.classification() == RuntimePayloadClassification::InstalledManaged,
            "a loaded package root is an installed runtime"
        );
        ensure!(
            runtime.executable_path() == fixture.executable.as_path(),
            "the launcher executable is the one resolved"
        );
        let expected = [package_payload(&package_root, "1.4.2")];
        ensure!(
            runtime.payloads() == expected.as_slice(),
            "the loaded package root is the payload: {:?}",
            runtime.payloads()
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// §3.1 rule 8: the payload is the runtime the process loaded, never a store
/// version that only shares its name. A loaded root outside the store whose
/// name is the store's current version is refused; the store's own version
/// directory (the control) is bound to that version.
///
/// Kills `runtime.rs:287:11`: replace `==` with `!=` in
/// `store_version_of_root` (the foreign root is taken for the store version of
/// its name, and the launch would pin a root it never loaded).
#[tokio::test]
async fn test_session_supervision_runtime_refuses_a_foreign_root_named_like_a_store_version()
-> Result<()> {
    let log = TestLog::new(
        "test_session_supervision_runtime_refuses_a_foreign_root_named_like_a_store_version",
    );
    let _serialized = environment_lock().lock().await;
    let environment = RuntimeEnvironment::clear();
    let result: Result<()> = async {
        let fixture = RuntimeFixture::new()?;
        let version = VersionId::new("rt-1")?;
        let store_version_root = fixture.store.stage_version(version.clone())?.commit()?;
        fixture.store.activate_version(&version)?;
        let foreign_root = fixture.directory.path().join("unpacked").join(version.as_str());
        std::fs::create_dir_all(&foreign_root)?;
        environment.set("AH_ACTIVATION_STORE", fixture.store_root.as_path());

        // Control: the store's own version directory is that version.
        environment.set("AH_RUNTIME_ROOT", store_version_root.as_path());
        let control = fixture.resolve("store-version-session")?;
        let expected = [ActivationPayloadIdentity {
            component: RUNTIME_COMPONENT.to_string(),
            version: version.as_str().to_string(),
            root: store_version_root.to_string_lossy().into_owned(),
            source: ActivationPayloadSource::ActivationStoreVersion,
        }];
        ensure!(
            control.payloads() == expected.as_slice(),
            "the store's version directory binds its version: {:?}",
            control.payloads()
        );

        // The foreign directory only carries the version's name.
        environment.set("AH_RUNTIME_ROOT", foreign_root.as_path());
        match fixture.resolve("foreign-root-session") {
            Ok(runtime) => bail!(
                "a loaded root outside the store was bound as {:?}",
                runtime.payloads()
            ),
            Err(error) => log.record(format!("foreign root: refused: {error:#}")),
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// §3.1 rule 8: the version of a loaded immutable package root is the first
/// non-blank of `AH_RUNTIME_VERSION`, `AH_DAEMON_PAYLOAD_VERSION` and
/// `AH_RUNNER_VERSION`, and, when all are blank, the loaded pointer's own
/// `version_id`. A blank variable never names the payload version.
///
/// Kills `runtime.rs:294:23`: delete `!` in `first_non_empty_environment`
/// (the blank `AH_RUNTIME_VERSION` becomes the payload version).
#[tokio::test]
async fn test_session_supervision_runtime_version_skips_blank_environment_values() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_runtime_version_skips_blank_environment_values");
    let _serialized = environment_lock().lock().await;
    let environment = RuntimeEnvironment::clear();
    let result: Result<()> = async {
        let fixture = RuntimeFixture::new()?;
        let metadata = BTreeMap::from([("version_id".to_string(), "1.4.2-pointer".to_string())]);
        let package_root = fixture.activate_package_root(metadata)?;
        environment.set("AH_ACTIVATION_STORE", fixture.store_root.as_path());
        environment.set("AH_RUNTIME_ROOT", package_root.as_path());

        // A blank AH_RUNTIME_VERSION names nothing; the next non-blank does.
        environment.set("AH_RUNTIME_VERSION", "   ");
        environment.set("AH_RUNNER_VERSION", "1.4.2");
        let runtime = fixture.resolve("blank-version-session")?;
        log.record(format!(
            "one blank variable: payloads={:?}",
            runtime.payloads()
        ));
        ensure!(
            runtime.payloads() == [package_payload(&package_root, "1.4.2")].as_slice(),
            "the first non-blank variable is the version: {:?}",
            runtime.payloads()
        );

        // Every variable blank: the loaded pointer's version_id is the version.
        environment.set("AH_RUNNER_VERSION", "\t");
        let runtime = fixture.resolve("all-blank-version-session")?;
        log.record(format!(
            "all variables blank: payloads={:?}",
            runtime.payloads()
        ));
        ensure!(
            runtime.payloads() == [package_payload(&package_root, "1.4.2-pointer")].as_slice(),
            "the loaded pointer's version_id is the version: {:?}",
            runtime.payloads()
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// The `sha256:<hex>` reference of `bytes`, computed by the test itself and
/// not by the code under test.
fn sha256_reference(bytes: &[u8]) -> Result<String> {
    use std::fmt::Write as _;
    let mut reference = String::from("sha256:");
    for byte in Sha256::digest(bytes).iter() {
        write!(reference, "{byte:02x}")?;
    }
    Ok(reference)
}

/// SS-7 and §3.1 rule 8: the identity a launch records for the Agent Harbor
/// runtime that starts the agent (the capsule's `executable_identity`, and a
/// development/source runtime's artifact identity) is the `sha256:<hex>`
/// digest of every byte of that executable. Both files are longer than three
/// reads of the resolver's 64 KiB buffer, no two of their reads see the same
/// bytes, and they differ from each other only in their third read, so the
/// digest of part of a file is told apart from the digest of all of it.
///
/// Kills `runtime.rs:301:32`: replace `*` with `/` in `sha256_file` (the read
/// buffer is empty, and every executable hashes as the empty input).
#[tokio::test]
async fn test_session_supervision_runtime_identity_hashes_the_whole_executable() -> Result<()> {
    let log = TestLog::new("test_session_supervision_runtime_identity_hashes_the_whole_executable");
    let _serialized = environment_lock().lock().await;
    // No installed-runtime marker: the resolver takes the executable for a
    // development/source runtime and records only its path and identity.
    let _environment = RuntimeEnvironment::clear();
    let result: Result<()> = async {
        let directory = tempfile::tempdir().context("create the executable directory")?;
        // 200 KiB with a period of 251 bytes, which does not divide 64 KiB.
        let original: Vec<u8> = (0_u8..251).cycle().take(200 * 1024).collect();
        let mut patched = original.clone();
        patched[150 * 1024] ^= 0xff;
        let first = directory.path().join("ah-original");
        let second = directory.path().join("ah-patched");
        std::fs::write(&first, &original).context("write the first executable")?;
        std::fs::write(&second, &patched).context("write the second executable")?;
        let first_expected = sha256_reference(&original)?;
        let second_expected = sha256_reference(&patched)?;

        let first_runtime = resolve_managed_runtime_for_executable(
            "executable-digest-session",
            RUNTIME_COMPONENT,
            first.clone(),
        )?;
        let second_runtime = resolve_managed_runtime_for_executable(
            "executable-digest-session",
            RUNTIME_COMPONENT,
            second,
        )?;
        log.record(format!(
            "original: expected={first_expected} resolved={}",
            first_runtime.executable_identity()
        ));
        log.record(format!(
            "patched: expected={second_expected} resolved={}",
            second_runtime.executable_identity()
        ));
        ensure!(
            first_runtime.executable_identity() == first_expected,
            "the runtime identity is the digest of the executable's bytes: {}",
            first_runtime.executable_identity()
        );
        let development = RuntimePayloadClassification::DevelopmentSource {
            executable_path: first.to_string_lossy().into_owned(),
            artifact_identity: first_expected,
        };
        ensure!(
            *first_runtime.classification() == development,
            "a development runtime records that digest as its artifact identity: {:?}",
            first_runtime.classification()
        );
        ensure!(
            second_runtime.executable_identity() == second_expected,
            "the second runtime identity is the digest of its own bytes: {}",
            second_runtime.executable_identity()
        );
        ensure!(
            first_runtime.executable_identity() != second_runtime.executable_identity(),
            "executables that differ past their first read have different identities"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}
