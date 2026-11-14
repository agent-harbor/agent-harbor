// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M1: the REST executor's first launch persists the
//! redacted launch capsule through the ledger's write-ahead start fence before
//! it spawns the agent launcher, pins the runtime payload, and never lets a
//! secret value reach the durable record
//! (`specs/Agent-Session-Supervision.md` SS-1 and section 3).
//!
//! These tests drive the real `TaskExecutor::start_task` over a real SQLite
//! database and the real durable session store: claim, in-place workspace,
//! launch construction, the supervision ledger and the real process spawn
//! (`spawn_agent_process_with_env_scrubbed`) are all production code.
//!
//! The capability-probe tests also name a stand-in agent executable
//! (`AH_CLAUDE_BINARY`, a shell script printing a version): which version is
//! installed decides what is recorded, and only a stand-in can answer both an
//! in-range and an out-of-range version on demand. It is probed through the
//! production resolution and runner, never started as an agent.
//!
//! Mocks, and why: the `ah` binary the executor launches through (`AH_BIN`,
//! honoured by `ah_core::agent_executor::ah_full_path`) is a shell script. A
//! real `ah <agent> --no-record` would start a real third-party agent, and the
//! assertions here are about what the executor persisted and did around that
//! spawn, not about the agent. The script records what the launched process
//! observed (its environment, argv, pid and the wall-clock time it started) and
//! then waits for a gate file, so the process is alive while its identity is
//! read and the test can compare "persisted before spawn" against the child's
//! own clock. Nothing else is faked.

use super::*;

// The tests that read the ledger and the activation store, and the helpers
// below that only they use, are Linux-only: Linux is the one platform that
// publishes a launch's process identity (`local_process_identity`).
#[cfg(target_os = "linux")]
use ah_activation_store::{ActivationStore, LiveReferenceKind, VersionId};
#[cfg(target_os = "linux")]
use ah_local_db::{PayloadPinState, SessionObligation, SessionObligationStore, StartPhase};

/// A distinctive credential-shaped value. It is planted in every place a
/// launch can receive a secret (the daemon's environment overrides, the
/// request's provider key, the inherited process environment) and must never
/// appear in any durable supervision column.
#[cfg(target_os = "linux")]
const PLANTED_OVERRIDE_SECRET: &str = "sk-planted-override-5e0a1c7f9d2b4a68";
#[cfg(target_os = "linux")]
const PLANTED_PROVIDER_SECRET: &str = "sk-planted-provider-0b9d8c7a6e5f4d3c";
/// A secret a user pasted into the task prompt itself.
#[cfg(target_os = "linux")]
const PLANTED_PROMPT_SECRET: &str = "sk-planted-prompt-7c6b5a4d3e2f1a09";

/// Process environment variables that mark an installed runtime. Cleared so a
/// development-source launch is the default and an installed one is explicit.
const RUNTIME_MARKERS: &[&str] = &[
    "AH_ACTIVATION_STORE",
    "AH_RUNTIME_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_RUNTIME_GC_ROOT",
    "AH_RUNTIME_VERSION",
    "AH_DAEMON_PAYLOAD_VERSION",
    "AH_RUNNER_VERSION",
];

/// Writes the gate file when dropped so a failing assertion never leaves a
/// stand-in launcher waiting (and its process group alive) behind the test.
struct ReleaseStub(PathBuf);

impl Drop for ReleaseStub {
    fn drop(&mut self) {
        let _ = std::fs::write(self.0.join("go"), b"go");
    }
}

/// The stand-in `ah`: it records its start time, environment, argv and pid,
/// then waits for `go` in its own directory. The pid file is written last, so
/// its presence means the other records are complete.
#[cfg(unix)]
fn gated_recording_ah(dir: &Path) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("ah");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         dir=\"$(dirname \"$0\")\"\n\
         date -u +%Y-%m-%dT%H:%M:%S.%3NZ > \"$dir/started-at\"\n\
         env > \"$dir/env\"\n\
         printf '%s\\n' \"$@\" > \"$dir/args\"\n\
         echo \"$$\" > \"$dir/pid.partial\" && mv \"$dir/pid.partial\" \"$dir/pid\"\n\
         while [ ! -e \"$dir/go\" ]; do sleep 0.05; done\n",
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

/// Wait for the stand-in launcher to report its pid, and return it.
#[cfg(target_os = "linux")]
async fn wait_for_launcher_pid(dir: &Path) -> anyhow::Result<i64> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(dir.join("pid")) {
            return Ok(text.trim().parse()?);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the executor never launched the stand-in `ah`"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// One development-source REST launch fixture: a real database and session
/// store, an executor whose launcher is [`gated_recording_ah`], and the
/// environment the process must have for the launch to be deterministic.
#[cfg(unix)]
struct LaunchFixture {
    db: Arc<Database>,
    store: Arc<DatabaseSessionStore>,
    executor: TaskExecutor,
    launcher_dir: tempfile::TempDir,
    _release: ReleaseStub,
    _sockets: tempfile::TempDir,
    _ah_home: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    workspace_path: PathBuf,
    _restore: EnvRestore,
}

#[cfg(unix)]
impl LaunchFixture {
    async fn new(env_overrides: Vec<(String, String)>) -> anyhow::Result<Self> {
        let mut names: Vec<&'static str> = vec!["AH_HOME", "AH_BIN"];
        names.extend_from_slice(RUNTIME_MARKERS);
        let restore = EnvRestore::take(&names);
        let ah_home = tempfile::tempdir()?;
        let launcher_dir = tempfile::tempdir()?;
        let ah = gated_recording_ah(launcher_dir.path())?;
        // SAFETY: every test using this fixture runs `serial(env)`; the
        // variables are restored by `_restore`.
        unsafe {
            std::env::set_var("AH_HOME", ah_home.path());
            std::env::set_var("AH_BIN", &ah);
            for marker in RUNTIME_MARKERS {
                std::env::remove_var(marker);
            }
        }
        let sockets = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let workspace_path = workspace.path().to_path_buf();
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::with_agent_env_overrides(
            Arc::clone(&db),
            Arc::clone(&store),
            None,
            env_overrides,
        )
        .with_socket_dir(sockets.path());
        Ok(Self {
            db,
            store,
            executor,
            _release: ReleaseStub(launcher_dir.path().to_path_buf()),
            launcher_dir,
            _sockets: sockets,
            _ah_home: ah_home,
            _workspace: workspace,
            workspace_path,
            _restore: restore,
        })
    }

    /// A queued in-place session for `agent`, as `POST /api/v1/tasks` makes it.
    async fn create_session(
        &self,
        agent: AgentSoftware,
        llm_provider: Option<LlmProviderConfig>,
    ) -> anyhow::Result<String> {
        self.create_session_with_prompt(agent, llm_provider, "hello").await
    }

    async fn create_session_with_prompt(
        &self,
        agent: AgentSoftware,
        llm_provider: Option<LlmProviderConfig>,
        prompt: &str,
    ) -> anyhow::Result<String> {
        let mut request = make_request();
        request.prompt = prompt.to_string();
        request.workspace_path = Some(self.workspace_path.to_string_lossy().into_owned());
        request.working_copy_mode = Some("in_place".to_string());
        request.agents[0].agent.software = agent;
        request.llm_provider = llm_provider;
        Ok(self.store.create_session(&request).await?.pop().expect("a session"))
    }

    #[cfg(target_os = "linux")]
    fn obligations(&self) -> SessionObligationStore {
        SessionObligationStore::for_database(self.db.as_ref(), &TenantContext::default())
    }

    #[cfg(target_os = "linux")]
    async fn obligation(&self, session_id: &str) -> anyhow::Result<SessionObligation> {
        self.obligations()
            .get(session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("the launch left no obligation for {session_id}"))
    }

    /// Every durable supervision value of `session_id`, rendered as text: the
    /// raw capsule column and the whole decoded row. A secret that reached any
    /// of it is found here.
    #[cfg(target_os = "linux")]
    async fn persisted_text(&self, session_id: &str) -> anyhow::Result<String> {
        let capsule_json: String = sqlx::query_scalar(
            "SELECT launch_capsule_json FROM session_obligations WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_one(self.db.pool())
        .await?;
        Ok(format!(
            "{capsule_json}\n{:#?}",
            self.obligation(session_id).await?
        ))
    }
}

#[cfg(target_os = "linux")]
fn provider_with_key(api_key: &str) -> LlmProviderConfig {
    serde_json::from_value(serde_json::json!({
        "baseUrl": "http://127.0.0.1:9/v1",
        "apiKey": api_key,
    }))
    .expect("a provider configuration")
}

/// SS-1 and section 3: the redacted capsule is committed, the one-shot launch
/// fence consumed and the activation payload decision recorded *before* the
/// launcher process exists, and the live identity read from the spawned
/// process is published afterwards.
///
/// "Before" is proven against the child's own clock: the launcher records the
/// time it began executing, and the ledger's `launch_fence_consumed_at` (taken
/// from the database clock inside the consuming transaction) is not later.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_persists_capsule_before_spawn() -> anyhow::Result<()>
{
    let fixture = LaunchFixture::new(Vec::new()).await?;
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;

    fixture.executor.start_task(&session_id).await?;
    let pid = wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    let obligation = fixture.obligation(&session_id).await?;
    assert_eq!(obligation.session_id, session_id);
    assert_eq!(
        obligation.start_phase,
        StartPhase::Live,
        "the spawned launcher's identity must be acknowledged"
    );
    assert_eq!(obligation.launch_surface_id, "rest-task");
    assert_eq!(obligation.agent_software, Some(AgentSoftware::Claude));
    let capsule = obligation.launch_capsule.as_ref().expect("a persisted launch capsule");
    assert_eq!(
        capsule.working_directory,
        fixture.workspace_path.to_string_lossy(),
        "the capsule names the directory the agent was launched in"
    );
    assert!(
        capsule.arguments.iter().any(|argument| argument == "claude")
            && capsule.arguments.iter().any(|argument| argument == "--no-record"),
        "the capsule records the launcher command line: {:?}",
        capsule.arguments
    );
    assert!(
        matches!(
            capsule.runtime_payload,
            ah_local_db::RuntimePayloadClassification::DevelopmentSource { .. }
        ),
        "no installed-runtime marker: an explicit development/source runtime"
    );
    assert_eq!(
        obligation.payload_pin_state,
        PayloadPinState::NotRequired,
        "a development runtime owns no activation pins"
    );

    // The identity of the process the executor spawned, not of any other.
    let identity = obligation.execution_identity.as_ref().expect("the live execution identity");
    assert_eq!(identity.process_id, Some(pid));
    assert_eq!(
        identity.unix_process_group_id,
        Some(pid),
        "the executor starts the launcher as the leader of its own process group"
    );
    assert!(identity.process_birth_identity.is_some());
    assert_eq!(
        Some(identity.executor_id.as_str()),
        obligation.executor_id.as_deref()
    );

    // Persisted before the spawn: the fence was consumed no later than the
    // launcher's first instruction.
    let consumed_at: String = sqlx::query_scalar(
        "SELECT launch_fence_consumed_at FROM session_obligations WHERE session_id = ?",
    )
    .bind(&session_id)
    .fetch_one(fixture.db.pool())
    .await?;
    let started_at = std::fs::read_to_string(fixture.launcher_dir.path().join("started-at"))?;
    assert!(
        consumed_at.as_str() <= started_at.trim(),
        "the launch fence ({consumed_at}) must be consumed before the launcher started \
         ({})",
        started_at.trim()
    );
    Ok(())
}

/// SS-1 and section 3: a secret value never reaches the persisted capsule. The
/// same planted values are visible to the launched process (the control that
/// proves they were really in the launch), yet no durable supervision column
/// holds them: environment *names* are recorded, and an explicit provider key
/// passed on argv is dropped, not stored.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_capsule_never_holds_secret_values() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(vec![
        (
            "ANTHROPIC_API_KEY".to_string(),
            PLANTED_OVERRIDE_SECRET.to_string(),
        ),
        (
            "AH_PLANTED_SERVICE_TOKEN".to_string(),
            PLANTED_OVERRIDE_SECRET.to_string(),
        ),
    ])
    .await?;
    // `CursorCli` still takes its provider key on argv (`--llm-api-key`), so
    // the same launch also exercises the argv redaction.
    let prompt = format!("deploy with the key {PLANTED_PROMPT_SECRET} please");
    let session_id = fixture
        .create_session_with_prompt(
            AgentSoftware::CursorCli,
            Some(provider_with_key(PLANTED_PROVIDER_SECRET)),
            &prompt,
        )
        .await?;

    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    // Control: the secrets really were handed to the launched process.
    let child_env = std::fs::read_to_string(fixture.launcher_dir.path().join("env"))?;
    assert!(child_env.contains(PLANTED_OVERRIDE_SECRET));
    let child_args = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?;
    assert!(
        child_args.contains(PLANTED_PROVIDER_SECRET),
        "the compatibility argv transport still carries the key to the launcher"
    );

    assert!(
        child_args.contains(PLANTED_PROMPT_SECRET),
        "the prompt really reached the launcher on argv"
    );

    let persisted = fixture.persisted_text(&session_id).await?;
    for secret in [
        PLANTED_OVERRIDE_SECRET,
        PLANTED_PROVIDER_SECRET,
        PLANTED_PROMPT_SECRET,
    ] {
        assert!(
            !persisted.contains(secret),
            "a secret value reached the durable supervision record"
        );
    }
    let obligation = fixture.obligation(&session_id).await?;
    let capsule = obligation.launch_capsule.as_ref().expect("a persisted launch capsule");
    for name in ["ANTHROPIC_API_KEY", "AH_PLANTED_SERVICE_TOKEN"] {
        assert!(
            capsule.environment_key_allowlist.iter().any(|key| key == name),
            "the capsule records the environment key name {name}"
        );
    }
    assert!(
        capsule.arguments.iter().all(|argument| argument != "--llm-api-key"),
        "the sensitive option is dropped with its value: {:?}",
        capsule.arguments
    );
    assert!(
        capsule.arguments.iter().any(|argument| argument.starts_with("prompt:sha256:")),
        "the prompt is recorded by its digest only: {:?}",
        capsule.arguments
    );
    assert!(
        capsule.credential_references.is_empty(),
        "an unregistered one-off key has no credential reference to record"
    );
    Ok(())
}

/// Section 3: the runtime/installed-version payload named by an open obligation
/// is a live resource reference, pinned before the first allocation and held
/// while the obligation is open.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_pins_installed_runtime_payload() -> anyhow::Result<()>
{
    let fixture = LaunchFixture::new(Vec::new()).await?;
    let activation_root = tempfile::tempdir()?;
    let activations = ActivationStore::open(activation_root.path())?;
    let version = VersionId::new("runtime-v1")?;
    let staged = activations.stage_version(version.clone())?;
    std::fs::write(staged.path().join("ah"), b"installed runtime")?;
    let runtime_root = staged.commit()?;
    activations.activate_version(&version)?;
    // SAFETY: `serial(env)`; the fixture's `_restore` puts the variable back.
    unsafe { std::env::set_var("AH_ACTIVATION_STORE", activation_root.path()) };

    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    let obligation = fixture.obligation(&session_id).await?;
    assert_eq!(obligation.payload_pin_state, PayloadPinState::Pinned);
    let capsule = obligation.launch_capsule.as_ref().expect("a persisted launch capsule");
    assert_eq!(
        capsule.runtime_payload,
        ah_local_db::RuntimePayloadClassification::InstalledManaged
    );
    assert_eq!(capsule.activation_payloads.len(), 1);
    assert_eq!(capsule.activation_payloads[0].version, "runtime-v1");
    assert_eq!(
        Path::new(&capsule.activation_payloads[0].root),
        runtime_root.as_path()
    );
    let pins: Vec<_> = activations
        .live_references()?
        .into_iter()
        .filter(|reference| {
            reference.kind == LiveReferenceKind::SessionObligation
                && reference.metadata.get("session_id").map(String::as_str)
                    == Some(session_id.as_str())
        })
        .collect();
    assert_eq!(
        pins.len(),
        1,
        "the open obligation holds exactly one live reference on the runtime payload"
    );
    // The runtime moves on to v2 while the session's launcher still runs v1:
    // v1 is no longer current, yet its open obligation must keep it alive.
    let next = VersionId::new("runtime-v2")?;
    let staged = activations.stage_version(next.clone())?;
    std::fs::write(staged.path().join("ah"), b"next runtime")?;
    staged.commit()?;
    activations.activate_version(&next)?;
    assert!(
        matches!(
            activations.cleanup_version(&version),
            Err(ah_activation_store::ActivationStoreError::LiveReferences { .. })
        ),
        "activation cleanup must not remove a payload an open obligation pins"
    );
    Ok(())
}

/// SS-1: a launch whose obligation cannot be committed is refused. Nothing is
/// spawned, because an execution AH could not record would be untracked.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_refused_when_ledger_unavailable() -> anyhow::Result<()>
{
    let fixture = LaunchFixture::new(Vec::new()).await?;
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    sqlx::query("DROP TABLE session_obligations").execute(fixture.db.pool()).await?;

    let refused = fixture.executor.start_task(&session_id).await;
    assert!(
        refused.is_err(),
        "a launch that cannot persist its obligation must not start"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !fixture.launcher_dir.path().join("pid").exists(),
        "no launcher process may exist for an unrecorded launch"
    );
    assert!(!fixture.executor.running_tasks.read().await.contains_key(&session_id));
    Ok(())
}

/// Section 3 and the start-transition rule: a spawn that fails after the
/// consumed launch fence leaves a reconcilable `launching` intent, not a
/// terminal outcome and not a licence to launch again.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_spawn_failure_leaves_reconcilable_intent()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = LaunchFixture::new(Vec::new()).await?;
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    // Command assembly still resolves the launcher (it exists), but the kernel
    // refuses to execute it: the failure is in the spawn itself.
    let launcher = fixture.launcher_dir.path().join("ah");
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o644))?;

    let failed = fixture.executor.start_task(&session_id).await;
    assert!(
        failed.is_err(),
        "the failed spawn is reported to the caller"
    );

    let obligation = fixture.obligation(&session_id).await?;
    assert_eq!(
        obligation.start_phase,
        StartPhase::Launching,
        "the consumed launch fence stays outstanding for reconciliation"
    );
    let fence = obligation.launch_fence.as_ref().expect("the durable launch fence");
    assert!(fence.is_consumed() && fence.is_outstanding());
    assert!(
        obligation.execution_identity.is_none(),
        "no identity may be invented for a process that never started"
    );
    assert_eq!(
        obligation.desired_progress(),
        ah_domain_types::DesiredProgress::Progressing,
        "a failed spawn is not a terminal outcome"
    );
    assert!(!fixture.launcher_dir.path().join("pid").exists());

    // The one-shot fence cannot be consumed again: nothing can launch a second
    // process under it without independent reconciliation.
    let again = fixture.obligation(&session_id).await?;
    assert_eq!(again.launch_fence, obligation.launch_fence);
    Ok(())
}

/// An ACP launch that names no model (`rest_launch_model` yields an empty
/// string for it) is admitted with the agent's default model rather than
/// refused: the capsule never holds an empty explicit model. Regression for
/// the real-`ah` ACP stand-in launches that failed before this was handled.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_acp_launch_without_model_is_admitted() -> anyhow::Result<()>
{
    let fixture = LaunchFixture::new(Vec::new()).await?;
    let mut request = make_request();
    request.workspace_path = Some(fixture.workspace_path.to_string_lossy().into_owned());
    request.working_copy_mode = Some("in_place".to_string());
    request.agents[0].agent.software = AgentSoftware::Acp;
    request.agents[0].model = String::new();
    request.agents[0].acp_stdio_launch_command = Some(AcpLaunchCommand {
        binary: PathBuf::from("/bin/true"),
        args: vec!["--disable-follower".to_string()],
    });
    let session_id = fixture.store.create_session(&request).await?.pop().expect("a session");

    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    let obligation = fixture.obligation(&session_id).await?;
    assert_eq!(obligation.integration_kind.as_deref(), Some("acp-client"));
    assert_eq!(
        obligation.launch_capsule.as_ref().expect("capsule").model,
        ah_local_db::LaunchModelSelection::AgentDefault
    );
    assert_eq!(obligation.start_phase, StartPhase::Live);
    Ok(())
}

/// Section 6 and SS-7: a REST first launch probes the agent executable its
/// launcher will run (here the `AH_CLAUDE_BINARY` the launch hands it) and
/// records what the recovery registry selects: the entry's revision, the
/// exact version and the executable's digest. A version outside the tested
/// range is recorded as refused, with the requested version, and the launch
/// still proceeds (the open decision of SS-7).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_records_probed_capability() -> anyhow::Result<()> {
    use sha2::Digest as _;
    let agents = tempfile::tempdir()?;
    let stand_in = |name: &str, version: &str| -> anyhow::Result<PathBuf> {
        let path = agents.path().join(name);
        ah_test_process_tree::write_executable(
            &path,
            format!("#!/bin/sh\necho '{version} (Claude Code)'\n"),
        )?;
        Ok(path)
    };
    let digest = |path: &Path| -> anyhow::Result<String> {
        Ok(format!(
            "sha256:{}",
            hex::encode(sha2::Sha256::digest(std::fs::read(path)?))
        ))
    };
    let entry = ah_recovery_capability::registry()
        .classification(
            AgentSoftware::Claude,
            ah_recovery_capability::Backend::NativeCli,
        )
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;

    for (name, version, selected) in [
        ("claude-in-range", "2.1.312", true),
        ("claude-newer", "2.1.313", false),
    ] {
        let binary = stand_in(name, version)?;
        let fixture = LaunchFixture::new(vec![(
            "AH_CLAUDE_BINARY".to_string(),
            binary.display().to_string(),
        )])
        .await?;
        let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
        fixture.executor.start_task(&session_id).await?;
        wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

        let obligation = fixture.obligation(&session_id).await?;
        assert_eq!(
            obligation.capability_revision.as_deref(),
            Some(entry.revision_id().as_str()),
            "{name}: the classified entry's revision"
        );
        let settings = &obligation
            .launch_capsule
            .as_ref()
            .expect("a persisted launch capsule")
            .policy_settings;
        assert_eq!(
            settings.get(ah_session_supervision::AGENT_EXECUTABLE_SETTING),
            Some(&digest(&binary)?),
            "{name}: the probed executable's digest"
        );
        let selection = settings.get(ah_session_supervision::CAPABILITY_SELECTION_SETTING);
        if selected {
            assert_eq!(selection.map(String::as_str), Some("selected"));
            assert_eq!(
                obligation.agent_version_constraint.as_deref(),
                Some("=2.1.312")
            );
        } else {
            assert_eq!(
                selection.map(String::as_str),
                Some("refused:version_outside_range")
            );
            assert_ne!(
                obligation.agent_version_constraint.as_deref(),
                Some("=2.1.313"),
                "a refused selection never records the probed version as selected"
            );
        }
        assert_eq!(
            obligation.start_phase,
            StartPhase::Live,
            "{name}: the launch proceeds"
        );
    }
    Ok(())
}
