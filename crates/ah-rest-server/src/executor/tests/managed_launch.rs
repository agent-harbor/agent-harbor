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
//!
//! The same script also answers `ah branch create` (the workspace provisioning
//! of an isolated launch): the real command allocates AgentHarborFS, ZFS or Git
//! workspaces under the user's profile, and these tests assert what the executor
//! committed around that call (the obligation naming the branch, the id it
//! handed the allocator, the capsule it bound afterwards), so the script creates
//! a real Git worktree under the test's directory and prints the real
//! command's JSON. The real command's handling of `--branch-id` is proven
//! against the real `ah` in `ah-cli`'s `branch_create_m17_tests`.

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
/// its presence means the other records are complete. Asked
/// `--print-launch-secret-needs` (the executor asks when the server holds a
/// launch secret), it answers at once that nothing is needed, as a real `ah`
/// with no credential-bearing or paid Extension does, rather than recording
/// the question as the launch and waiting out the executor's bound.
///
/// `ah branch create --json ...` (the workspace provisioning the executor runs
/// before it launches an isolated session) is the other invocation it
/// serves: it records its argv in `branch-create-args`, fails when the test
/// created `fail-branch-create`, and otherwise really creates a git worktree
/// of `--cwd` under `worktrees/<--branch-id>` and prints the
/// `WorkspacePrepareOutput` JSON the real command prints, with the members in
/// `branch-create-extra` added when the test wrote that file. With
/// `branch-create-same-folder` it names `--cwd` itself instead. The git repository,
/// the worktree and the filesystem are real; only the `ah` binary is a script.
///
/// `ignore-term` in the launcher's directory makes the launcher ignore
/// `SIGTERM`, so retiring it needs the containment's escalation and a test can
/// observe a process that is still alive after a stop returned.
#[cfg(unix)]
fn gated_recording_ah(dir: &Path) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("ah");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         dir=\"$(dirname \"$0\")\"\n\
         for arg in \"$@\"; do\n\
           if [ \"$arg\" = --print-launch-secret-needs ]; then\n\
             if [ -e \"$dir/needs.json\" ]; then cat \"$dir/needs.json\"; exit 0; fi\n\
             echo '{\"vault_passphrase\":false,\"platform_token\":false}'; exit 0\n\
           fi\n\
         done\n\
         if [ -n \"$AH_LAUNCH_SECRETS_FD\" ]; then cat \"/proc/self/fd/$AH_LAUNCH_SECRETS_FD\" > \"$dir/secrets\"; fi\n\
         if [ \"$1\" = branch ] && [ \"$2\" = create ]; then\n\
           printf '%s\\n' \"$@\" > \"$dir/branch-create-args\"\n\
           if [ -e \"$dir/fail-branch-create\" ]; then echo 'injected branch create failure' >&2; exit 1; fi\n\
           while [ $# -gt 0 ]; do\n\
             case \"$1\" in --cwd) cwd=\"$2\"; shift ;; --branch-id) id=\"$2\"; shift ;; esac\n\
             shift\n\
           done\n\
           wt=\"$dir/worktrees/$id\"\n\
           if [ -e \"$dir/branch-create-same-folder\" ]; then wt=\"$cwd\"; else\n\
           git -C \"$cwd\" worktree add -q --detach \"$wt\" HEAD >&2 || exit 1; fi\n\
           extra=\"$(cat \"$dir/branch-create-extra\" 2>/dev/null)\"\n\
           printf '{\"exec_path\":\"%s\",\"working_copy\":\"worktree\",\"provider\":\"git\",\"branch_id\":\"%s\"%s}\\n' \"$wt\" \"$id\" \"$extra\"\n\
           exit 0\n\
         fi\n\
         if [ -e \"$dir/ignore-term\" ]; then trap '' TERM; fi\n\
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
    executor: Arc<TaskExecutor>,
    launcher_dir: tempfile::TempDir,
    _release: ReleaseStub,
    _sockets: tempfile::TempDir,
    _ah_home: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    workspace_path: PathBuf,
    /// The directory of the database file, for a fixture over one
    /// ([`Self::with_session_credentials`]); `None` for an in-memory one.
    /// Only a Linux-only test reads it; elsewhere it only keeps the
    /// directory alive.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    db_dir: Option<tempfile::TempDir>,
    _restore: EnvRestore,
}

#[cfg(unix)]
impl LaunchFixture {
    async fn new(env_overrides: Vec<(String, String)>) -> anyhow::Result<Self> {
        Self::build(env_overrides, None).await
    }

    /// The fixture over a database *file* (so a test can read every byte the
    /// server wrote) and a store that keeps each session's one-off LLM
    /// credential in `credentials` (`crate::session_credentials`), as a
    /// daemon with a credential registry does.
    #[cfg(target_os = "linux")]
    async fn with_session_credentials(
        env_overrides: Vec<(String, String)>,
        credentials: crate::session_credentials::SharedSessionCredentials,
    ) -> anyhow::Result<Self> {
        Self::build(env_overrides, Some(credentials)).await
    }

    async fn build(
        env_overrides: Vec<(String, String)>,
        credentials: Option<crate::session_credentials::SharedSessionCredentials>,
    ) -> anyhow::Result<Self> {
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
        let (db, db_dir) = match credentials {
            None => (Arc::new(Database::open_in_memory().await?), None),
            Some(_) => {
                let db_dir = tempfile::tempdir()?;
                let url = format!("sqlite:{}", db_dir.path().join("daemon.sqlite").display());
                (
                    Arc::new(Database::open(&url, &Default::default()).await?),
                    Some(db_dir),
                )
            }
        };
        let store = Arc::new(
            DatabaseSessionStore::new(Arc::clone(&db)).with_session_credentials(credentials),
        );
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
            executor: Arc::new(executor),
            _release: ReleaseStub(launcher_dir.path().to_path_buf()),
            launcher_dir,
            _sockets: sockets,
            _ah_home: ah_home,
            _workspace: workspace,
            workspace_path,
            db_dir,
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

    /// Have the executor hand each launch a session registration token for
    /// this server at `url` (the executor is not yet shared). Only a
    /// Linux-only test uses it.
    #[cfg(target_os = "linux")]
    fn with_session_registration_url(mut self, url: &str) -> Self {
        let executor = Arc::try_unwrap(self.executor)
            .unwrap_or_else(|_| panic!("the fixture's executor is not shared yet"));
        self.executor = Arc::new(executor.with_session_registration_url(Some(url.to_string())));
        self
    }

    /// The fixture's executor as a server that serves several people builds
    /// it without its administrator's setting (the executor is not yet
    /// shared).
    fn for_several_people(mut self) -> Self {
        let executor = Arc::try_unwrap(self.executor)
            .unwrap_or_else(|_| panic!("the fixture's executor is not shared yet"));
        self.executor = Arc::new(
            executor.with_other_peoples_tasks_refusal(Some(super::several_people_refusal())),
        );
        self
    }

    /// Install a launch probe (the executor is not yet shared).
    #[cfg(target_os = "linux")]
    fn with_launch_probe(mut self, probe: Arc<dyn crate::launch_fence::LaunchProbe>) -> Self {
        let executor = Arc::try_unwrap(self.executor)
            .unwrap_or_else(|_| panic!("the fixture's executor is not shared yet"));
        self.executor = Arc::new(executor.with_launch_probe(probe));
        self
    }

    /// Make the fixture's workspace a git repository with one commit, so the
    /// stand-in `ah branch create` can really add a worktree of it.
    #[cfg(target_os = "linux")]
    fn init_git_workspace(&self) -> anyhow::Result<()> {
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["add", "-A"],
            vec![
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&self.workspace_path)
                .status()?;
            anyhow::ensure!(
                status.success(),
                "git {args:?} failed in the fixture workspace"
            );
        }
        Ok(())
    }

    /// A queued `git_worktree` session: the executor provisions its workspace
    /// through `ah branch create` before it launches the agent.
    #[cfg(target_os = "linux")]
    async fn create_worktree_session(&self) -> anyhow::Result<String> {
        let mut request = make_request();
        request.workspace_path = Some(self.workspace_path.to_string_lossy().into_owned());
        request.working_copy_mode = Some("git_worktree".to_string());
        request.agents[0].agent.software = AgentSoftware::Claude;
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
    // Cursor CLI's provider key travels as `CURSOR_API_KEY`, never on argv
    // (M2 P9b; no agent a REST launch admits takes `--llm-api-key` any more).
    // The capsule's removal of an argv credential is proven where the
    // redaction is defined, `ah-local-db` `session_obligations.rs`.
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
    assert!(
        child_env.contains(&format!("CURSOR_API_KEY={PLANTED_PROVIDER_SECRET}")),
        "the provider key reaches the launcher in its environment"
    );
    let child_args = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?;
    assert!(
        !child_args.contains(PLANTED_PROVIDER_SECRET),
        "the provider key is on no command line"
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
        capsule
            .arguments
            .iter()
            .any(|argument| argument.starts_with("--prompt=prompt:sha256:")),
        "the prompt is recorded by its digest only: {:?}",
        capsule.arguments
    );
    assert!(
        capsule.credential_references.is_empty(),
        "a one-off key this server keeps no vault for has no entry to refer to"
    );
    Ok(())
}

/// Whether any file directly in `dir` holds `needle`, and which.
#[cfg(target_os = "linux")]
fn files_holding(dir: &Path, needle: &str) -> anyhow::Result<Vec<PathBuf>> {
    let mut holding = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path)?;
        if bytes.windows(needle.len()).any(|window| window == needle.as_bytes()) {
            holding.push(path);
        }
    }
    Ok(holding)
}

/// Agent Session Supervision §3.1 rule 3 and SS-2, on the daemon's REST-task
/// path (the one `LaunchSupervisedSession`, and so `ah <agent> --supervised`,
/// reaches): a one-off provider key (`llmProvider.apiKey`) is held in the
/// vault as an entry associated with its session, and the capsule records the
/// variable name and a `vault://` reference to that entry, never the value.
///
/// a. The key is sealed when the session is created; the launched agent gets
///    it, the capsule names `ANTHROPIC_API_KEY` and the reference, the entry
///    the reference names opens to the key, and no byte of the database file
///    (session row, launch parameters, ledger, capsule) holds it.
/// b. A locked vault (the server's passphrase is wrong) refuses the creation
///    with an error asking the owner to unlock it, before anything exists: no
///    session row, no obligation, nothing the executor can claim, no
///    workspace, no launcher process, no vault entry.
/// c. A session that completes (the recorder's terminal publication, the
///    path a REST session's normal end takes) leaves no entry behind, so the
///    capsule's reference never outlives the session on success.
///
/// The vault is real, in a temporary directory, as the session-credential
/// tests of `executor/tests/mod.rs` use it; the launcher is the fixture's
/// stand-in `ah` (see the module comment).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_one_off_key_is_held_in_the_vault_with_its_session()
-> anyhow::Result<()> {
    use crate::session_credentials::{
        session_credential_reference, session_of_credential_reference,
    };
    const PASS: &str = "one-off-key-vault-pass";

    // a. The flag key is held in the vault, and the capsule refers to it.
    let (vault_dir, credentials) = session_vault(PASS);
    let fixture = LaunchFixture::with_session_credentials(Vec::new(), credentials.clone()).await?;
    let session_id = fixture
        .create_session(
            AgentSoftware::Claude,
            Some(provider_with_key(PLANTED_PROVIDER_SECRET)),
        )
        .await?;
    assert!(
        vault_holds(vault_dir.path(), &session_id),
        "the one-off key is sealed in the vault when the session is created"
    );
    fixture.executor.start_task(&session_id).await?;
    let pid = wait_for_launcher_pid(fixture.launcher_dir.path()).await?;
    let child_env = std::fs::read_to_string(fixture.launcher_dir.path().join("env"))?;
    assert!(
        child_env.contains(&format!("ANTHROPIC_API_KEY={PLANTED_PROVIDER_SECRET}")),
        "control: the launched agent really got the key"
    );

    let obligation = fixture.obligation(&session_id).await?;
    assert_eq!(obligation.start_phase, StartPhase::Live);
    let capsule = obligation.launch_capsule.as_ref().expect("a persisted launch capsule");
    assert!(
        capsule.environment_key_allowlist.iter().any(|name| name == "ANTHROPIC_API_KEY"),
        "the capsule records the key's variable name: {:?}",
        capsule.environment_key_allowlist
    );
    let reference = session_credential_reference(&session_id);
    assert!(
        reference.starts_with("vault://"),
        "a vault reference: {reference}"
    );
    assert_eq!(
        capsule.credential_references,
        vec![reference.clone()],
        "the capsule records the vault reference to the session's entry"
    );
    // Recovery reads the entry through the reference (§3.1 rule 3): the
    // session it names is this one, and its entry opens to the key.
    let referenced =
        session_of_credential_reference(&capsule.credential_references[0]).expect("a session");
    assert_eq!(referenced, session_id);
    let mut vault = ah_vault::Vault::open(vault_dir.path());
    vault.unlock(PASS)?;
    let held = zeroize::Zeroizing::new(vault.open_session_credential(referenced)?);
    vault.lock();
    assert_eq!(
        held.as_slice(),
        PLANTED_PROVIDER_SECRET.as_bytes(),
        "the referenced entry holds the key"
    );
    // The value is nowhere at rest but sealed in the vault: not in the
    // capsule or any ledger column, and not in any byte of the database file
    // (or its journal), whose session row and launch parameters are there.
    let persisted = fixture.persisted_text(&session_id).await?;
    assert!(
        !persisted.contains(PLANTED_PROVIDER_SECRET),
        "the key reached the durable supervision record"
    );
    let db_dir = fixture.db_dir.as_ref().expect("a database file").path();
    assert!(
        db_dir.join("daemon.sqlite").is_file(),
        "vacuity guard: the database is a file"
    );
    assert!(
        !files_holding(db_dir, &session_id)?.is_empty(),
        "vacuity guard: the session's row is in the database files"
    );
    assert_eq!(
        files_holding(db_dir, PLANTED_PROVIDER_SECRET)?,
        Vec::<PathBuf>::new(),
        "the key reached the database"
    );
    assert_eq!(
        files_holding(
            &vault_dir.path().join("vault").join("objects"),
            PLANTED_PROVIDER_SECRET
        )?,
        Vec::<PathBuf>::new(),
        "the vault holds the key sealed, not in the clear"
    );

    // c. The session completes: its entry goes, so the reference does not
    // outlive it. The recorder publishes the terminal status before the
    // launcher exits.
    fixture
        .store
        .publish_recorder_terminal_status(&session_id, SessionStatus::Completed)
        .await?;
    assert!(
        !vault_holds(vault_dir.path(), &session_id),
        "a completed session's entry stayed in the vault"
    );
    std::fs::write(fixture.launcher_dir.path().join("go"), b"go")?;
    wait_until_gone(pid).await?;
    drop(fixture);

    // b. A locked vault refuses the creation before anything exists.
    let (vault_dir, _unlocking) = session_vault(PASS);
    let locked: crate::session_credentials::SharedSessionCredentials =
        Arc::new(crate::session_credentials::VaultSessionCredentials::new(
            vault_dir.path().to_path_buf(),
            Some("not-the-vault-pass".to_string()),
        ));
    let fixture = LaunchFixture::with_session_credentials(Vec::new(), locked.clone()).await?;
    // A worktree session, so a launch would also allocate a workspace.
    fixture.init_git_workspace()?;
    let mut request = make_request();
    request.workspace_path = Some(fixture.workspace_path.to_string_lossy().into_owned());
    request.working_copy_mode = Some("git_worktree".to_string());
    request.agents[0].agent.software = AgentSoftware::Claude;
    request.llm_provider = Some(provider_with_key(PLANTED_PROVIDER_SECRET));
    let refusal = match fixture.store.create_session(&request).await {
        Ok(ids) => panic!("a task with a one-off key was created under a locked vault: {ids:?}"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        refusal.contains("the vault is locked") && refusal.contains("unlock"),
        "the refusal asks the owner to unlock the vault: {refusal}"
    );
    assert!(
        !refusal.contains(PLANTED_PROVIDER_SECRET),
        "the refusal holds no secret"
    );
    let rows = |table: &'static str| {
        let pool = fixture.db.pool().clone();
        async move {
            sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&pool)
                .await
        }
    };
    assert_eq!(rows("sessions").await?, 0, "no session row");
    assert_eq!(rows("task_launch_params").await?, 0, "no launch parameters");
    assert_eq!(rows("session_obligations").await?, 0, "no obligation");
    assert!(
        fixture.store.list_sessions(&Default::default()).await?.is_empty(),
        "no session the executor could claim"
    );
    // The executor's own poll finds nothing to launch.
    fixture.executor.process_queued_tasks().await?;
    assert!(
        !fixture.launcher_dir.path().join("pid").exists()
            && !fixture.launcher_dir.path().join("branch-create-args").exists(),
        "no launcher process and no workspace allocation ran"
    );
    assert!(
        !fixture.launcher_dir.path().join("worktrees").exists(),
        "no workspace was created"
    );
    assert_eq!(
        locked.held_sessions().map_err(anyhow::Error::msg)?,
        Vec::<String>::new(),
        "no vault entry"
    );
    Ok(())
}

/// The secret shield's values (`AH_SHIELD_SECRET`) reach a server-launched `ah`
/// only through its launch-secrets descriptor (`ah_proc_contain::launch_secrets`),
/// when it says it shields secrets: never through the environment it inherits,
/// and never in the durable launch capsule. The stand-in `ah` answers the needs
/// question from `needs.json` and copies what the descriptor holds to `secrets`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_shield_values_reach_the_launch_only_through_its_descriptor() -> anyhow::Result<()> {
    const SHIELD_VALUE: &str = "planted-shield-value-2f8e61c0";
    // SAFETY: serialized with every other test that touches the environment.
    unsafe {
        std::env::set_var("AH_SECRET_SHIELD_MODE", "on");
        std::env::set_var("AH_SHIELD_SECRET", SHIELD_VALUE);
    }
    struct Unset;
    impl Drop for Unset {
        fn drop(&mut self) {
            // SAFETY: as above.
            unsafe {
                std::env::remove_var("AH_SECRET_SHIELD_MODE");
                std::env::remove_var("AH_SHIELD_SECRET");
            }
        }
    }
    let _unset = Unset;
    let fixture = LaunchFixture::new(Vec::new()).await?;
    std::fs::write(
        fixture.launcher_dir.path().join("needs.json"),
        r#"{"vault_passphrase":false,"platform_token":false,"shield":true}"#,
    )?;
    let session_id = fixture
        .create_session(
            AgentSoftware::CursorCli,
            Some(provider_with_key("sk-unrelated")),
        )
        .await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    let handed = std::fs::read_to_string(fixture.launcher_dir.path().join("secrets"))?;
    let handed: ah_proc_contain::launch_secrets::LaunchSecrets = serde_json::from_str(&handed)?;
    assert_eq!(
        handed.shield_value("AH_SHIELD_SECRET"),
        Some(SHIELD_VALUE),
        "the descriptor carries the shield's values"
    );
    let child_env = std::fs::read_to_string(fixture.launcher_dir.path().join("env"))?;
    assert!(
        child_env.contains("AH_SECRET_SHIELD_MODE=on"),
        "vacuity: the mode is the child's"
    );
    assert!(
        !child_env.contains(SHIELD_VALUE) && !child_env.contains("AH_SHIELD_SECRET="),
        "the launch inherited the shield's values"
    );
    assert!(
        !fixture.persisted_text(&session_id).await?.contains(SHIELD_VALUE),
        "the shield's values reached the durable supervision record"
    );
    Ok(())
}

/// Platform TPWI connector hosts rule 5 (decision 21): "The server that places
/// the session mints the token: one random token per session … It hands the
/// token to the launcher through the launch secrets (an inherited descriptor,
/// never the environment, the command line or a file)". The launch's
/// descriptor carries a token for its own session and for this server; the
/// token is in neither the launch's environment, its arguments nor the durable
/// supervision record; it registers the session's record exactly once through
/// the server's registration; and an executor with no registration URL hands
/// no token at all.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_a_launch_is_handed_its_sessions_single_use_registration_token() -> anyhow::Result<()>
{
    use crate::session_connector_record::{Registration, register_with_token};
    use ah_extensions::approved_call::{SessionConnectorRecord, SessionTrustClassId};
    const URL: &str = "http://127.0.0.1:9/api/v1";
    let fixture = LaunchFixture::new(Vec::new()).await?.with_session_registration_url(URL);
    let session_id = fixture
        .create_session(
            AgentSoftware::CursorCli,
            Some(provider_with_key("sk-unrelated")),
        )
        .await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    let handed = std::fs::read_to_string(fixture.launcher_dir.path().join("secrets"))
        .map_err(|error| anyhow::anyhow!("the launch was handed no descriptor: {error}"))?;
    let handed: ah_proc_contain::launch_secrets::LaunchSecrets = serde_json::from_str(&handed)?;
    let registration = handed
        .session_registration
        .ok_or_else(|| anyhow::anyhow!("the descriptor carries no registration token"))?;
    assert_eq!(registration.session_id, session_id);
    assert_eq!(registration.server_url, URL);
    assert!(registration.token.len() >= 64, "a 256-bit token");
    let child_env = std::fs::read_to_string(fixture.launcher_dir.path().join("env"))?;
    let child_args = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?;
    assert!(
        child_env.contains("PATH="),
        "vacuity: the environment was read"
    );
    assert!(
        !child_env.contains(&registration.token) && !child_args.contains(&registration.token),
        "the token reached the launch's environment or arguments"
    );
    assert!(
        !fixture.persisted_text(&session_id).await?.contains(&registration.token),
        "the token reached the durable supervision record"
    );

    let record = SessionConnectorRecord {
        trust_class: SessionTrustClassId::ThirdPartyNoStore,
        third_party_grant: true,
        frozen_bindings: Vec::new(),
    };
    assert_eq!(
        register_with_token(&fixture.db, &session_id, &registration.token, &record).await?,
        Registration::Registered,
        "the handed token registers the session"
    );
    assert_eq!(
        register_with_token(&fixture.db, &session_id, &registration.token, &record).await?,
        Registration::InvalidToken,
        "once"
    );
    Ok(())
}

/// The control of the test above, one variable changed: an executor with no
/// registration URL mints no token, so its launch, which needs nothing else,
/// is handed no descriptor.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_an_executor_without_a_registration_url_hands_no_token() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?;
    let session_id = fixture
        .create_session(
            AgentSoftware::CursorCli,
            Some(provider_with_key("sk-unrelated")),
        )
        .await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;
    assert!(
        !fixture.launcher_dir.path().join("secrets").exists(),
        "a launch was handed a descriptor with nothing to hand it"
    );
    let tokens: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_registration_tokens")
        .fetch_one(fixture.db.pool())
        .await?;
    assert_eq!(tokens, 0, "no token was minted");
    Ok(())
}

/// A launch that needs nothing is handed nothing: while this server holds a
/// launch secret (so it asks the launch what it needs), a launch that answers
/// that it needs none gets no launch-secrets descriptor and no socket, the
/// variables naming neither, and the secret is in neither its environment nor
/// anything it was handed (`ah_proc_contain::launch_secrets`).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_a_launch_that_needs_nothing_is_handed_no_descriptor() -> anyhow::Result<()> {
    const PASSPHRASE: &str = "planted-passphrase-91c4e7";
    // SAFETY: serialized with every other test that touches the environment.
    unsafe {
        std::env::set_var("AH_VAULT_PASSPHRASE", PASSPHRASE);
    }
    struct Unset;
    impl Drop for Unset {
        fn drop(&mut self) {
            // SAFETY: as above.
            unsafe {
                std::env::remove_var("AH_VAULT_PASSPHRASE");
            }
        }
    }
    let _unset = Unset;
    let fixture = LaunchFixture::new(Vec::new()).await?;
    std::fs::write(
        fixture.launcher_dir.path().join("needs.json"),
        r#"{"vault_passphrase":false,"platform_token":false,"shield":false}"#,
    )?;
    let session_id = fixture
        .create_session(
            AgentSoftware::CursorCli,
            Some(provider_with_key("sk-unrelated")),
        )
        .await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    let child_env = std::fs::read_to_string(fixture.launcher_dir.path().join("env"))?;
    assert!(
        child_env.contains("PATH="),
        "vacuity: the launch's environment was read"
    );
    for name in [
        ah_proc_contain::launch_secrets::FD_ENV,
        ah_proc_contain::launch_secrets::SOCKET_ENV,
    ] {
        assert!(
            !child_env.contains(&format!("{name}=")),
            "a launch that needs nothing was handed {name}"
        );
    }
    assert!(
        !fixture.launcher_dir.path().join("secrets").exists(),
        "a launch that needs nothing was handed a descriptor"
    );
    assert!(
        !child_env.contains(PASSPHRASE),
        "the launch inherited the passphrase"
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

/// On a server that serves several people, without its administrator's
/// setting, a task created as `POST /api/v1/tasks` makes it is refused at its
/// start, and nothing is spawned.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_task_created_on_a_server_for_several_people_is_not_started() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?.for_several_people();
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    let refused = fixture
        .executor
        .start_task(&session_id)
        .await
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_default();
    assert!(
        refused.contains(crate::hosted_placement::RUN_TASKS_OF_OTHER_PEOPLE_KEY),
        "the start must be refused with the setting named: {refused:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !fixture.launcher_dir.path().join("pid").exists(),
        "no launcher process may exist for a refused task"
    );
    assert!(!fixture.executor.running_tasks.read().await.contains_key(&session_id));
    Ok(())
}

/// A repository's file never sets the administrator's setting: the task's
/// own repository allows it in `.agents/config.toml` and
/// `.agents/config.user.toml`, and its start is still refused.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_repositorys_file_never_sets_the_administrators_setting() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?.for_several_people();
    let agents = fixture.workspace_path.join(".agents");
    std::fs::create_dir_all(&agents)?;
    for name in ["config.toml", "config.user.toml"] {
        std::fs::write(
            agents.join(name),
            "[execution]\nrun_tasks_of_other_people = true\n",
        )?;
    }
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    let refused = fixture
        .executor
        .start_task(&session_id)
        .await
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_default();
    assert!(
        refused.contains(crate::hosted_placement::RUN_TASKS_OF_OTHER_PEOPLE_KEY),
        "a repository's file never sets the administrator's setting: {refused:?}"
    );
    assert!(!fixture.executor.running_tasks.read().await.contains_key(&session_id));
    Ok(())
}

/// A scheduled or forked task reaches the executor as a queued session, as a
/// created one does: the executor's poll fails it there, and its events say
/// why, naming the setting.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_queued_task_on_a_server_for_several_people_fails_and_says_why() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?.for_several_people();
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    fixture.executor.process_queued_tasks().await?;
    let status = fixture
        .store
        .get_session(&session_id)
        .await?
        .map(|internal| internal.session.status);
    assert_eq!(
        status,
        Some(SessionStatus::Failed),
        "the poll must fail a task it may not start"
    );
    let events = fixture.store.get_session_events(&session_id).await?;
    let key = crate::hosted_placement::RUN_TASKS_OF_OTHER_PEOPLE_KEY.as_bytes();
    assert!(
        events.iter().any(|event| matches!(
            event,
            SessionEvent::Log(log) if log.message.windows(key.len()).any(|window| window == key)
        )),
        "the session's events must say why, naming the setting"
    );
    assert!(!fixture.launcher_dir.path().join("pid").exists());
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

/// What the launch probe saw the moment a session's workspace intent had been
/// committed and its workspace did not exist yet.
#[cfg(target_os = "linux")]
#[derive(Clone)]
struct IntentObservation {
    obligation: Option<SessionObligation>,
    worktree_exists: bool,
    branch_create_ran: bool,
}

/// Observes (and can "crash") a launch at
/// [`crate::launch_fence::LaunchStage::WorkspaceIntentCommitted`]: after the
/// obligation naming the session's branch was committed, before the executor
/// runs `ah branch create`. It reads the real ledger and the real filesystem;
/// for a session marked with [`Self::crash_at_intent`] it never returns, which
/// is what a daemon dying at that instant looks like to the durable state (the
/// test then drops the launch future).
#[cfg(target_os = "linux")]
struct WorkspaceIntentProbe {
    db: Arc<Database>,
    launcher_dir: PathBuf,
    crash: std::sync::Mutex<HashSet<String>>,
    observed: std::sync::Mutex<HashMap<String, IntentObservation>>,
    reached: tokio::sync::Notify,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for WorkspaceIntentProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkspaceIntentProbe")
    }
}

#[cfg(target_os = "linux")]
impl WorkspaceIntentProbe {
    fn new(db: Arc<Database>, launcher_dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            db,
            launcher_dir: launcher_dir.to_path_buf(),
            crash: Default::default(),
            observed: Default::default(),
            reached: tokio::sync::Notify::new(),
        })
    }

    fn crash_at_intent(&self, session_id: &str) {
        self.crash.lock().expect("probe lock").insert(session_id.to_string());
    }

    fn observation(&self, session_id: &str) -> Option<IntentObservation> {
        self.observed.lock().expect("probe lock").get(session_id).cloned()
    }

    /// Wait until the launch of `session_id` reached the stage.
    async fn wait_for(&self, session_id: &str) -> anyhow::Result<IntentObservation> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let notified = self.reached.notified();
            if let Some(seen) = self.observation(session_id) {
                return Ok(seen);
            }
            anyhow::ensure!(
                tokio::time::timeout_at(deadline, notified).await.is_ok(),
                "the launch of {session_id} never reached the workspace intent stage"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[async_trait::async_trait]
impl crate::launch_fence::LaunchProbe for WorkspaceIntentProbe {
    async fn reached(&self, session_id: &str, stage: crate::launch_fence::LaunchStage) {
        if stage != crate::launch_fence::LaunchStage::WorkspaceIntentCommitted {
            return;
        }
        let obligation =
            SessionObligationStore::for_database(self.db.as_ref(), &TenantContext::default())
                .get(session_id)
                .await
                .expect("read the ledger at the intent stage");
        let branch = ah_session_supervision::workspace_branch_id(session_id);
        self.observed.lock().expect("probe lock").insert(
            session_id.to_string(),
            IntentObservation {
                obligation,
                worktree_exists: self.launcher_dir.join("worktrees").join(branch).exists(),
                branch_create_ran: self.launcher_dir.join("branch-create-args").exists(),
            },
        );
        self.reached.notify_waiters();
        if self.crash.lock().expect("probe lock").contains(session_id) {
            std::future::pending::<()>().await;
        }
    }
}

/// The value after `option` in a line-per-argument record (`args`,
/// `branch-create-args`) the stand-in `ah` wrote.
#[cfg(target_os = "linux")]
fn option_value(record: &str, option: &str) -> Option<String> {
    let mut lines = record.lines();
    lines.find(|line| *line == option)?;
    lines.next().map(str::to_string)
}

/// The workspace obligation of a worktree session as it must look from the
/// moment the workspace intent is committed until a launch fence exists: open,
/// planned, owning its branch, with a provisional capsule over the source
/// directory and nothing allocated or launched under it.
#[cfg(target_os = "linux")]
fn assert_workspace_intent(
    obligation: &SessionObligation,
    session_id: &str,
    source: &Path,
) -> anyhow::Result<String> {
    let branch = ah_session_supervision::workspace_branch_id(session_id);
    assert_eq!(obligation.session_id, session_id);
    assert_eq!(obligation.branch_id.as_deref(), Some(branch.as_str()));
    assert_eq!(
        obligation.owner_id.as_deref(),
        Some(branch.as_str()),
        "the branch is the ownership root, so its id is the owner identity"
    );
    assert_eq!(obligation.start_phase, StartPhase::Planned);
    assert_eq!(
        obligation.desired_progress(),
        ah_domain_types::DesiredProgress::Progressing,
        "an intent is an open obligation, not a terminal outcome"
    );
    assert!(obligation.allocation_fence.is_none() && obligation.launch_fence.is_none());
    assert!(
        obligation.execution_identity.is_none(),
        "nothing was launched under it"
    );
    let capsule = obligation.launch_capsule.as_ref().expect("a provisional capsule");
    assert!(
        ah_session_supervision::capsule_is_provisional(capsule),
        "the capsule is provisional until the workspace exists: {:?}",
        capsule.policy_settings
    );
    assert_eq!(
        capsule.working_directory,
        source.to_string_lossy(),
        "a provisional capsule names the directory the workspace is derived from"
    );
    assert_eq!(
        capsule.policy_settings.get(ah_session_supervision::WORKSPACE_BRANCH_SETTING),
        Some(&branch)
    );
    Ok(branch)
}

/// `ah branch create` is told whether the session it provisions runs in a
/// sandbox: one whose task names no sandbox does, one that names the profile
/// `disabled` does not. The stand-in records its arguments and then fails, so
/// nothing is launched.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn branch_create_is_told_whether_the_session_runs_in_a_sandbox() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?;
    fixture.init_git_workspace()?;
    std::fs::write(fixture.launcher_dir.path().join("fail-branch-create"), b"")?;
    let record = fixture.launcher_dir.path().join("branch-create-args");
    for (profile, expected) in [(None, true), (Some("disabled"), false)] {
        let mut request = make_request();
        request.workspace_path = Some(fixture.workspace_path.to_string_lossy().into_owned());
        request.working_copy_mode = Some("git_worktree".to_string());
        request.agents[0].agent.software = AgentSoftware::Claude;
        if let Some(profile) = profile {
            request.sandbox = Some(serde_json::from_value(
                serde_json::json!({ "profile": profile }),
            )?);
        }
        let session = fixture.store.create_session(&request).await?.pop().expect("a session");
        let error = fixture
            .executor
            .start_task(&session)
            .await
            .expect_err("the stand-in fails to create the branch");
        let args = std::fs::read_to_string(&record)
            .map_err(|_| anyhow::anyhow!("the branch was not asked for: {error:#}"))?;
        assert_eq!(
            args.lines().any(|arg| arg == ah_core::branch_ops::FOR_SANDBOX_OPTION),
            expected,
            "with the sandbox profile {profile:?} the branch must be asked for accordingly"
        );
        assert!(
            args.lines().any(|arg| arg == ah_core::branch_ops::FOR_LAUNCH_OPTION),
            "a session's branch must be asked for as a launch's: {args}"
        );
    }
    Ok(())
}

/// The executor's own poll starts what a schedule or a full server left queued.
/// It asks for the branch as a direct start does.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_queued_sessions_branch_is_asked_for_as_a_sandboxed_sessions() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?;
    fixture.init_git_workspace()?;
    std::fs::write(fixture.launcher_dir.path().join("fail-branch-create"), b"")?;
    fixture.create_worktree_session().await?;
    fixture.executor.process_queued_tasks().await?;
    let args = std::fs::read_to_string(fixture.launcher_dir.path().join("branch-create-args"))?;
    assert!(
        args.lines().any(|arg| arg == ah_core::branch_ops::FOR_SANDBOX_OPTION),
        "a queued session's branch was asked for without a sandbox: {args}"
    );
    Ok(())
}

/// A hook that `ah branch create` skipped is named, with the reason, in the
/// session's own log (`specs/Configuration.md` § "[branch] Section").
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_skipped_hook_is_reported_in_the_sessions_log() -> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?;
    fixture.init_git_workspace()?;
    let reason = "skipped the hook for this test";
    std::fs::write(
        fixture.launcher_dir.path().join("branch-create-extra"),
        format!(r#","skipped_hooks":["{reason}"]"#),
    )?;
    let session = fixture.create_worktree_session().await?;
    fixture.executor.start_task(&session).await?;
    let events = fixture.store.get_session_events(&session).await?;
    assert!(
        serde_json::to_string(&events)?.contains(reason),
        "the session's log says why: {events:?}"
    );
    Ok(())
}

/// SS-1 and section 3.1 rule 7 (write-ahead before allocation): the obligation
/// that owns a launch-allocated workspace, naming the branch and its owner, is
/// committed before `ah branch create` runs.
///
/// Three launches of real `git_worktree` sessions over a real git repository
/// and database, with the stand-in `ah` creating real worktrees:
///
/// 1. a launch that "crashes" after the intent commit and before provisioning
///    leaves a durable, open, reconcilable obligation naming a branch that
///    does not exist, and nothing launched;
/// 2. a provisioning failure leaves the same open intent, no fence and no
///    process, and a second start cannot launch the session;
/// 3. a normal launch continues the same obligation (same id, no second one):
///    the allocator is handed the obligation's branch, the provisional capsule
///    is replaced by the final one naming the realized worktree, the launcher
///    runs there, and the obligation, which names the branch for as long as it
///    is open, still does after the launcher is gone.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_workspace_intent_precedes_provisioning() -> anyhow::Result<()>
{
    let fixture = LaunchFixture::new(Vec::new()).await?;
    fixture.init_git_workspace()?;
    let probe = WorkspaceIntentProbe::new(Arc::clone(&fixture.db), fixture.launcher_dir.path());
    let fixture = fixture.with_launch_probe(probe.clone());
    let source = fixture.workspace_path.clone();
    let worktrees = fixture.launcher_dir.path().join("worktrees");
    let create_args = fixture.launcher_dir.path().join("branch-create-args");
    let guard = |branch: String| {
        let db = Arc::clone(&fixture.db);
        async move { SessionObligationStore::open_obligation_names_branch(db.pool(), &branch).await }
    };

    // 1. The daemon dies after the intent commit and before provisioning.
    let crashed = fixture.create_worktree_session().await?;
    probe.crash_at_intent(&crashed);
    let launch = tokio::spawn({
        let executor = Arc::clone(&fixture.executor);
        let session_id = crashed.clone();
        async move { executor.start_task(&session_id).await }
    });
    let seen = probe.wait_for(&crashed).await?;
    launch.abort();
    assert!(launch.await.is_err_and(|error| error.is_cancelled()));
    let committed = seen.obligation.as_ref().expect("the intent is committed at the stage");
    let branch = assert_workspace_intent(committed, &crashed, &source)?;
    assert!(
        !seen.worktree_exists && !seen.branch_create_ran,
        "the obligation must be durable before any workspace allocation starts"
    );
    let after_crash = fixture.obligation(&crashed).await?;
    assert_eq!(
        &after_crash, committed,
        "the intent survives the launch that wrote it"
    );
    assert!(
        guard(branch.clone()).await?,
        "an open obligation names the branch"
    );
    assert!(!worktrees.join(&branch).exists() && !create_args.exists());
    assert!(
        !fixture.launcher_dir.path().join("pid").exists(),
        "nothing was launched"
    );

    // 2. Provisioning fails: the intent stays open, nothing launches, and a
    // second start cannot launch the session either.
    let failing = fixture.create_worktree_session().await?;
    std::fs::write(fixture.launcher_dir.path().join("fail-branch-create"), b"")?;
    let error = fixture
        .executor
        .start_task(&failing)
        .await
        .expect_err("a failed workspace provisioning fails the start");
    assert!(
        format!("{error:#}").contains("injected branch create failure"),
        "the provisioning failure is reported: {error:#}"
    );
    std::fs::remove_file(fixture.launcher_dir.path().join("fail-branch-create"))?;
    let failed = fixture.obligation(&failing).await?;
    let failed_branch = assert_workspace_intent(&failed, &failing, &source)?;
    let args = std::fs::read_to_string(&create_args)?;
    assert_eq!(
        option_value(&args, "--branch-id").as_deref(),
        Some(failed_branch.as_str()),
        "the allocator was handed the branch the obligation names"
    );
    assert!(guard(failed_branch.clone()).await?);
    assert!(!worktrees.join(&failed_branch).exists());
    assert!(matches!(
        fixture.store.get_session(&failing).await?.expect("session").session.status,
        SessionStatus::Failed
    ));
    fixture.executor.start_task(&failing).await?;
    assert_eq!(
        fixture.obligation(&failing).await?,
        failed,
        "a second start neither re-admits nor advances the obligation"
    );
    assert!(
        !fixture.launcher_dir.path().join("pid").exists(),
        "no duplicate launch"
    );

    // 3. A normal launch continues the very obligation the intent committed.
    // (Forget the failed attempt's record of the allocator invocation so the
    // stage observation below is about this launch only.)
    std::fs::remove_file(&create_args)?;
    let launched = fixture.create_worktree_session().await?;
    fixture.executor.start_task(&launched).await?;
    let pid = wait_for_launcher_pid(fixture.launcher_dir.path()).await?;
    let seen = probe.observation(&launched).expect("the stage was reached");
    let intent = seen.obligation.as_ref().expect("committed before provisioning");
    let branch = assert_workspace_intent(intent, &launched, &source)?;
    assert!(!seen.worktree_exists && !seen.branch_create_ran);

    let live = fixture.obligation(&launched).await?;
    assert_eq!(
        live.obligation_id, intent.obligation_id,
        "one obligation, not two"
    );
    assert_eq!(live.start_effect_root_id, intent.start_effect_root_id);
    assert_eq!(live.branch_id.as_deref(), Some(branch.as_str()));
    assert_eq!(live.start_phase, StartPhase::Live);
    let capsule = live.launch_capsule.as_ref().expect("the final capsule");
    let worktree = worktrees.join(&branch);
    assert!(
        worktree.join(".git").exists(),
        "the stand-in made a real git worktree"
    );
    assert!(!ah_session_supervision::capsule_is_provisional(capsule));
    assert_eq!(
        capsule.policy_settings.get(ah_session_supervision::WORKSPACE_BINDING_SETTING),
        Some(&ah_session_supervision::WORKSPACE_BOUND.to_string())
    );
    assert_eq!(
        capsule.policy_settings.get(ah_session_supervision::WORKSPACE_BRANCH_SETTING),
        Some(&branch)
    );
    assert_eq!(
        capsule.working_directory,
        worktree.to_string_lossy(),
        "the final capsule names the realized workspace"
    );
    assert_eq!(
        option_value(&capsule.arguments.join("\n"), "--cwd").as_deref(),
        Some(worktree.to_string_lossy().as_ref())
    );
    let args = std::fs::read_to_string(&create_args)?;
    assert_eq!(
        option_value(&args, "--branch-id").as_deref(),
        Some(branch.as_str())
    );
    let launched_args = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?;
    assert_eq!(
        option_value(&launched_args, "--cwd").as_deref(),
        Some(worktree.to_string_lossy().as_ref()),
        "the launcher ran in the workspace the obligation's capsule names"
    );

    // The launcher dies; the obligation is still open and still names the
    // branch, so the owner-death reapers keep the workspace.
    std::fs::write(fixture.launcher_dir.path().join("go"), b"go")?;
    wait_until_gone(pid).await?;
    assert!(
        guard(branch).await?,
        "the open obligation outlives its launcher"
    );
    Ok(())
}

/// Whether `pid` no longer runs (absent, or a zombie awaiting its reaper).
#[cfg(target_os = "linux")]
fn process_is_gone(pid: i64) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.chars().next())
            .is_some_and(|state| state == 'Z' || state == 'X'),
    }
}

#[cfg(target_os = "linux")]
async fn wait_until_gone(pid: i64) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !process_is_gone(pid) {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "process {pid} is still running"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}

/// Section 3 (vendor-native model omission): a REST launch that names no model
/// does not invent one. The capsule records the agent's own default and the
/// independently re-prepared command (and the command the launcher really
/// received) carries no `--model`; a named model is recorded verbatim and
/// reaches both unchanged.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_does_not_invent_default_models() -> anyhow::Result<()>
{
    for (named, expected) in [
        (None, ah_local_db::LaunchModelSelection::AgentDefault),
        (
            Some("sonnet"),
            ah_local_db::LaunchModelSelection::Explicit {
                model: "sonnet".to_string(),
            },
        ),
    ] {
        let fixture = LaunchFixture::new(Vec::new()).await?;
        let mut request = make_request();
        request.workspace_path = Some(fixture.workspace_path.to_string_lossy().into_owned());
        request.working_copy_mode = Some("in_place".to_string());
        request.agents[0].agent.software = AgentSoftware::Claude;
        request.agents[0].model = named.unwrap_or_default().to_string();
        let session_id = fixture.store.create_session(&request).await?.pop().expect("a session");

        fixture.executor.start_task(&session_id).await?;
        wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

        let obligation = fixture.obligation(&session_id).await?;
        let capsule = obligation.launch_capsule.as_ref().expect("a persisted launch capsule");
        assert_eq!(capsule.model, expected, "model named: {named:?}");
        let received = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?;
        let recorded = capsule.arguments.join("\n");
        assert_eq!(
            option_value(&recorded, "--model").as_deref(),
            named,
            "the capsule's re-prepared command carries the named model and no other"
        );
        assert_eq!(
            option_value(&received, "--model").as_deref(),
            named,
            "the launcher received the named model and no other"
        );
        if named.is_none() {
            assert!(
                !recorded.lines().any(|line| line == "--model")
                    && !received.lines().any(|line| line == "--model"),
                "no `--model` appears when none was named"
            );
        }
    }
    Ok(())
}

/// SS-1 and section 4: the interval between the spawn and the registration of
/// the running task is not a gap in the stop/cancel guarantee. A launch whose
/// future is dropped (a shutdown, a timeout, an aborted request task) after its
/// process is running, while the registry's write lock is still contended,
/// leaves the process registered and joinable: a later REST cancel finds it,
/// waits for its retirement (the launcher ignores `SIGTERM`, so that takes the
/// containment's escalation), and the obligation, which published the live
/// identity, stays open and reconcilable.
///
/// Before the registration was made independent of the launch future, the
/// dropped future dropped the only handle: the drop requested the process'
/// retirement, but nothing registered gave a later stop or cancel a barrier,
/// so it returned while the process tree still ran.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_handoff_is_discoverable_after_cancel()
-> anyhow::Result<()> {
    let fixture = LaunchFixture::new(Vec::new()).await?;
    std::fs::write(fixture.launcher_dir.path().join("ignore-term"), b"")?;
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;

    // Contend the registry: the launch can spawn its process but not publish it.
    let registry = Arc::clone(&fixture.executor.running_tasks).write_owned().await;
    let launch = tokio::spawn({
        let executor = Arc::clone(&fixture.executor);
        let session_id = session_id.clone();
        async move { executor.start_task(&session_id).await }
    });
    let pid = wait_for_launcher_pid(fixture.launcher_dir.path()).await?;
    assert!(
        !process_is_gone(pid),
        "the launcher is running while the registry is still contended"
    );
    launch.abort();
    let _ = launch.await;
    drop(registry);

    // The process is discoverable by a later caller although the launch that
    // started it is gone.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if fixture.executor.running_tasks.read().await.contains_key(&session_id) {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the running launcher (pid {pid}) was never published to the registry after its \
             launch was cancelled: a later cancel has no retirement barrier to join"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !process_is_gone(pid),
        "the launcher is still running before the cancel"
    );

    fixture.executor.cancel_task(&session_id).await?;
    assert!(
        process_is_gone(pid),
        "the cancel returned before the launcher's retirement was joined"
    );
    assert!(!fixture.executor.running_tasks.read().await.contains_key(&session_id));

    let obligation = fixture.obligation(&session_id).await?;
    assert_eq!(obligation.start_phase, StartPhase::Live);
    assert_eq!(
        obligation.execution_identity.as_ref().and_then(|identity| identity.process_id),
        Some(pid),
        "the identity of the process the launch started was published"
    );
    assert_eq!(
        obligation.desired_progress(),
        ah_domain_types::DesiredProgress::Progressing,
        "a cancelled launch does not close the obligation; reconciliation owns that"
    );
    Ok(())
}

/// A source-built daemon, a launch that really runs a loaded installed
/// runtime, and an installation that is incomplete, from the one place the
/// runtime payload is decided.
#[cfg(target_os = "linux")]
struct InstalledRuntimeFixture {
    _directory: tempfile::TempDir,
    store: ActivationStore,
    v1: VersionId,
    v1_root: PathBuf,
    v2_root: PathBuf,
}

#[cfg(target_os = "linux")]
impl InstalledRuntimeFixture {
    /// An activation store holding runtime v1 and v2, with v2 current: the
    /// activation moved on while a process that loaded v1 still runs.
    fn with_v2_current() -> anyhow::Result<Self> {
        let directory = tempfile::tempdir()?;
        let store = ActivationStore::open(directory.path())?;
        let mut roots = Vec::new();
        for name in ["runtime-v1", "runtime-v2"] {
            let version = VersionId::new(name)?;
            let staged = store.stage_version(version.clone())?;
            std::fs::write(staged.path().join("ah"), name.as_bytes())?;
            roots.push(staged.commit()?);
            store.activate_version(&version)?;
        }
        let v2_root = roots.pop().expect("v2");
        let v1_root = roots.pop().expect("v1");
        Ok(Self {
            _directory: directory,
            store,
            v1: VersionId::new("runtime-v1")?,
            v1_root,
            v2_root,
        })
    }
}

/// Section 3 (the runtime payload named by an open obligation is a live
/// resource reference) with the payload decided by the runtime the launching
/// process loaded:
///
/// 1. an activation that moved the current runtime to v2 while the daemon still
///    runs v1 (`AH_RUNTIME_ROOT` names v1): the launch pins v1, never v2, so
///    v1's cleanup stays blocked while v2's is not, even though the source
///    daemon's `AH_DAEMON_PAYLOAD_VERSION` fingerprint is also exported;
/// 2. `AH_DAEMON_PAYLOAD_VERSION` alone (a source-built daemon, whose spawner
///    always computes it) is not an installed-runtime marker: the launch is an
///    explicit development/source launch that owns no pins;
/// 3. an installation that is genuinely incomplete (a loaded runtime root with
///    no activation store) fails closed: nothing starts and no obligation is
///    admitted.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_activation_pin_binds_loaded_runtime_identity()
-> anyhow::Result<()> {
    const SOURCE_FINGERPRINT: &str = "0.0.0-dev|bin:/src/ah:1:2:3:4:5|runtime-tools:abc";

    // 1. v1 loaded, v2 current.
    {
        let fixture = LaunchFixture::new(Vec::new()).await?;
        let installed = InstalledRuntimeFixture::with_v2_current()?;
        // SAFETY: `serial(env)`; the fixture's `_restore` puts the variables back.
        unsafe {
            std::env::set_var("AH_ACTIVATION_STORE", installed.store.root());
            std::env::set_var("AH_RUNTIME_ROOT", &installed.v1_root);
            std::env::set_var("AH_DAEMON_PAYLOAD_VERSION", SOURCE_FINGERPRINT);
        }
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
            installed.v1_root.as_path(),
            "the pin names the runtime the process loaded, not the current activation"
        );
        assert!(
            matches!(
                installed.store.cleanup_version(&installed.v1),
                Err(ah_activation_store::ActivationStoreError::LiveReferences { .. })
            ),
            "the loaded runtime's cleanup is blocked by the open obligation"
        );
        assert!(
            installed.store.blockers_for_root(&installed.v2_root)?.is_empty(),
            "the current runtime, which this process never loaded, is not pinned"
        );
    }

    // 2. A source-built daemon's payload fingerprint alone installs nothing.
    {
        let fixture = LaunchFixture::new(Vec::new()).await?;
        // SAFETY: as above.
        unsafe { std::env::set_var("AH_DAEMON_PAYLOAD_VERSION", SOURCE_FINGERPRINT) };
        let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
        fixture.executor.start_task(&session_id).await?;
        wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

        let obligation = fixture.obligation(&session_id).await?;
        assert_eq!(obligation.start_phase, StartPhase::Live);
        assert_eq!(obligation.payload_pin_state, PayloadPinState::NotRequired);
        assert!(matches!(
            obligation.launch_capsule.as_ref().expect("capsule").runtime_payload,
            ah_local_db::RuntimePayloadClassification::DevelopmentSource { .. }
        ));
    }

    // 3. A loaded runtime root with no activation store is an incomplete
    // installation, not a development runtime.
    {
        let fixture = LaunchFixture::new(Vec::new()).await?;
        let installed = InstalledRuntimeFixture::with_v2_current()?;
        // SAFETY: as above.
        unsafe {
            std::env::set_var("AH_RUNTIME_ROOT", &installed.v1_root);
            std::env::set_var("AH_DAEMON_PAYLOAD_VERSION", SOURCE_FINGERPRINT);
        }
        let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
        let error = fixture
            .executor
            .start_task(&session_id)
            .await
            .expect_err("an incomplete installation must not launch");
        assert!(
            format!("{error:#}").contains("may not downgrade"),
            "the refusal names the missing activation store: {error:#}"
        );
        assert!(!fixture.launcher_dir.path().join("pid").exists());
        assert!(fixture.obligations().get(&session_id).await?.is_none());
    }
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

/// SS-17 on the path of a launch that allocates its own workspace: its
/// obligation was committed (`commit_workspace_intent`) before the agent was
/// probed, so it names no native session id then; the launch that continues it
/// chooses one, records it on that obligation before its capsule is bound
/// (and so before any fence), and passes it to the agent with the selected
/// entry's `--session-id`. The capsule's arguments and the launcher's argv
/// name the same id.
///
/// The agent executable is a stand-in answering the version the registry's
/// Claude Code entry tests (for the reason the module comment gives), so that
/// entry is selected; a refused selection fixes no id and fails the UUID check.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_workspace_launch_records_native_session_id_before_binding()
-> anyhow::Result<()> {
    let agents = tempfile::tempdir()?;
    let binary = agents.path().join("claude");
    ah_test_process_tree::write_executable(&binary, "#!/bin/sh\necho '2.1.312 (Claude Code)'\n")?;
    let fixture = LaunchFixture::new(vec![(
        "AH_CLAUDE_BINARY".to_string(),
        binary.display().to_string(),
    )])
    .await?;
    fixture.init_git_workspace()?;
    let probe = WorkspaceIntentProbe::new(Arc::clone(&fixture.db), fixture.launcher_dir.path());
    let fixture = fixture.with_launch_probe(probe.clone());

    let session_id = fixture.create_worktree_session().await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    // The intent was committed before the id was chosen: this is the path
    // that records it on an existing obligation.
    let seen = probe.observation(&session_id).expect("the intent stage was reached");
    let intent = seen.obligation.as_ref().expect("the intent is committed");
    assert_workspace_intent(intent, &session_id, &fixture.workspace_path)?;
    assert_eq!(
        intent.native_identities.native_session_id, None,
        "the workspace intent names no native session id yet"
    );

    let live = fixture.obligation(&session_id).await?;
    assert_eq!(
        live.obligation_id, intent.obligation_id,
        "one obligation, not two"
    );
    assert_eq!(live.start_phase, StartPhase::Live);
    let recorded = live
        .native_identities
        .native_session_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("the launch recorded no native session id"))?;
    let parsed = uuid::Uuid::parse_str(&recorded)?;
    assert_eq!(parsed.hyphenated().to_string(), recorded, "canonical UUID");

    // What the launcher hands the agent: the arguments after its last `--`
    // (`ah agent record` also takes an AH `--session-id`, the session's own id,
    // before the first one).
    let agent_arguments = |arguments: &[String]| -> Vec<String> {
        let start = arguments.iter().rposition(|argument| argument == "--").map_or(0, |i| i + 1);
        arguments[start..].to_vec()
    };
    let expected = vec!["--session-id".to_string(), recorded.clone()];
    let capsule = live.launch_capsule.as_ref().expect("the final capsule");
    assert!(!ah_session_supervision::capsule_is_provisional(capsule));
    assert_eq!(
        agent_arguments(&capsule.arguments),
        expected,
        "the bound capsule passes the recorded id to the agent: {:?}",
        capsule.arguments
    );
    let launched: Vec<String> = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        agent_arguments(&launched),
        expected,
        "the launcher passes the recorded id to the agent: {launched:?}"
    );
    Ok(())
}

/// The launch secrets (`ah_proc_contain::launch_secrets`) go through the managed
/// launch: a launch that needs the vault passphrase gets it on its descriptor,
/// and neither the value nor the descriptor's variable reaches the durable
/// supervision record, whose capsule is projected before the descriptor exists.
///
/// The stand-in `ah` (a shell script, for the reason the module comment gives)
/// also answers the executor's `--print-launch-secret-needs` question: it says
/// the launch needs the passphrase, as a real `ah` does for an effective set
/// that declares credentials. As the launcher it copies what it reads on
/// `AH_LAUNCH_SECRETS_FD`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_hands_over_its_secrets_outside_the_capsule()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    const PLANTED_PASSPHRASE: &str = "planted-vault-passphrase-3f8e2d1c9b7a";
    let _restore = EnvRestore::take(&[
        "AH_VAULT_PASSPHRASE",
        "AH_VAULT_PASSPHRASE_FILE",
        "AH_PLATFORM_TOKEN",
        "CREDENTIALS_DIRECTORY",
    ]);
    let fixture = LaunchFixture::new(Vec::new()).await?;
    // SAFETY: `serial(env)`; restored by `_restore`.
    unsafe {
        std::env::set_var("AH_VAULT_PASSPHRASE", PLANTED_PASSPHRASE);
        std::env::remove_var("AH_VAULT_PASSPHRASE_FILE");
        std::env::remove_var("AH_PLATFORM_TOKEN");
        std::env::remove_var("CREDENTIALS_DIRECTORY");
    }
    let dir = fixture.launcher_dir.path();
    std::fs::write(
        dir.join("ah"),
        "#!/bin/sh\n\
         dir=\"$(dirname \"$0\")\"\n\
         for arg in \"$@\"; do\n\
           if [ \"$arg\" = --print-launch-secret-needs ]; then\n\
             echo '{\"vault_passphrase\":true,\"platform_token\":false}'; exit 0\n\
           fi\n\
         done\n\
         env > \"$dir/env\"\n\
         if [ -n \"$AH_LAUNCH_SECRETS_FD\" ]; then eval \"cat <&$AH_LAUNCH_SECRETS_FD\" > \"$dir/handed\"; fi\n\
         echo \"$$\" > \"$dir/pid.partial\" && mv \"$dir/pid.partial\" \"$dir/pid\"\n\
         while [ ! -e \"$dir/go\" ]; do sleep 0.05; done\n",
    )?;
    std::fs::set_permissions(dir.join("ah"), std::fs::Permissions::from_mode(0o755))?;

    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(dir).await?;

    let child_env = std::fs::read_to_string(dir.join("env"))?;
    assert!(
        child_env.contains("AH_LAUNCH_SECRETS_FD="),
        "vacuity guard: the launch needed something and was given a descriptor\n{child_env}"
    );
    let handed = std::fs::read_to_string(dir.join("handed")).unwrap_or_default();
    assert!(
        handed.contains(PLANTED_PASSPHRASE),
        "the managed launch hands the passphrase over on its descriptor: {handed:?}"
    );
    assert!(
        !child_env.contains(PLANTED_PASSPHRASE) && !child_env.contains("AH_VAULT_PASSPHRASE="),
        "the passphrase is not in the launcher's environment"
    );
    let persisted = fixture.persisted_text(&session_id).await?;
    assert!(
        !persisted.contains(PLANTED_PASSPHRASE),
        "a handed-over secret reached the durable supervision record"
    );
    assert!(
        !persisted.contains("AH_LAUNCH_SECRETS_FD"),
        "the descriptor's variable is set on the process only, after the capsule: {persisted}"
    );
    Ok(())
}

/// The capability probe of a managed launch runs the agent's binary from the
/// server, before the launch exists, so it removes what the launch removes:
/// a server secret set in the server's environment never reaches the probed
/// binary. The stand-in `claude` (the launch's `AH_CLAUDE_BINARY`) records its
/// environment and answers a version in the tested range.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_launch_probes_its_agent_without_the_servers_secrets()
-> anyhow::Result<()> {
    const PLANTED_PASSPHRASE: &str = "planted-vault-passphrase-6a1c0e9f4d2b";
    let _restore = EnvRestore::take(&["AH_VAULT_PASSPHRASE"]);
    let agents = tempfile::tempdir()?;
    let probed_env = agents.path().join("probed-env");
    let binary = agents.path().join("claude");
    ah_test_process_tree::write_executable(
        &binary,
        format!(
            "#!/bin/sh\nenv > '{}'\necho '2.1.312 (Claude Code)'\n",
            probed_env.display()
        ),
    )?;
    let fixture = LaunchFixture::new(vec![(
        "AH_CLAUDE_BINARY".to_string(),
        binary.display().to_string(),
    )])
    .await?;
    // SAFETY: `serial(env)`; restored by `_restore`.
    unsafe { std::env::set_var("AH_VAULT_PASSPHRASE", PLANTED_PASSPHRASE) };

    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

    let probed = std::fs::read_to_string(&probed_env)
        .map_err(|error| anyhow::anyhow!("vacuity guard: the probe ran the binary: {error}"))?;
    assert!(
        probed.contains("AH_CLAUDE_BINARY="),
        "vacuity guard: the probe ran in the launch's environment\n{probed}"
    );
    assert!(
        !probed.contains(PLANTED_PASSPHRASE) && !probed.contains("AH_VAULT_PASSPHRASE="),
        "the capability probe inherited the server's vault passphrase"
    );
    Ok(())
}

/// A canary provider key for the Supported-launch credential tests below.
#[cfg(target_os = "linux")]
const CANARY_PROVIDER_KEY: &str = "sk-canary-launch-argv-3f8e2d1c0b9a4e57";

/// What one Supported software's REST first launch and dormant relaunch
/// produced, collected before its fixture (and its directories) is dropped.
#[cfg(target_os = "linux")]
struct SupportedLaunch {
    software: AgentSoftware,
    /// The secret environment variables the entry's resume recipe declares
    /// (`CURSOR_API_KEY` for Cursor CLI); empty when it declares none.
    declared: Vec<String>,
    session_id: String,
    first_args: String,
    first_env: Vec<(String, String)>,
    relaunch: ResumedLaunchInputs,
    /// Whether the relaunch resumed a recorded id (`false`: the registry
    /// cannot resume this software from a session Agent Harbor holds, so the
    /// relaunch is a fresh launch replaying the prompts).
    relaunch_resumes_an_id: bool,
    /// The durable supervision record of the session (capsule and row).
    persisted: String,
    /// Every regular file the launch left in the fixture's directories (the
    /// stand-in launcher's recorded argv, the AH home, the socket directory,
    /// the workspace), except the launcher's `env`: the child environment, the
    /// one place the key belongs. `(path, contents)`.
    files: Vec<(PathBuf, String)>,
}

/// Every regular file under `root`, read as lossy UTF-8.
#[cfg(target_os = "linux")]
fn files_under(
    root: &Path,
    skip: &[&Path],
    out: &mut Vec<(PathBuf, String)>,
) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let path = entry?.path();
        if skip.iter().any(|skipped| *skipped == path) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            files_under(&path, skip, out)?;
        } else if meta.is_file() {
            let bytes = std::fs::read(&path)?;
            out.push((path, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
    Ok(())
}

/// Launch, through the REST executor, one session of every software that has
/// a Supported native-CLI recovery entry with the canary provider key, and
/// compute its dormant relaunch: the real `TaskExecutor::start_task` and the
/// real `resumed_launch_inputs`, both through `apply_session_llm_provider`.
#[cfg(target_os = "linux")]
async fn launch_every_supported_native_entry() -> anyhow::Result<Vec<SupportedLaunch>> {
    use ah_recovery_capability::{Backend, EnvValue, registry};

    let mut supported: Vec<AgentSoftware> = registry()
        .entries()
        .iter()
        .filter(|entry| entry.key.backend == Backend::NativeCli && entry.supervision_promised())
        .map(|entry| entry.key.software)
        .collect();
    supported.sort_by_key(|software| software.cli_arg());
    supported.dedup();
    // Vacuity guard: the Supported set holds both agents whose key used to
    // travel as `--llm-api-key` (Cursor CLI, agy) and the env-only ones.
    for required in [
        AgentSoftware::CursorCli,
        AgentSoftware::AntiGravity,
        AgentSoftware::Claude,
    ] {
        anyhow::ensure!(
            supported.contains(&required),
            "{required:?} must be a Supported entry: {supported:?}"
        );
    }

    let provider: LlmProviderConfig = serde_json::from_value(serde_json::json!({
        "baseUrl": "http://127.0.0.1:9/v1",
        "apiKey": CANARY_PROVIDER_KEY,
        // Copilot BYOK refuses to launch without an explicit model.
        "model": "canary-model",
    }))?;
    let mut launches = Vec::new();
    for software in supported {
        let declared: Vec<String> = registry()
            .native_resume(software)
            .map(|resume| {
                resume
                    .recipe
                    .env
                    .iter()
                    .filter(|binding| matches!(binding.value, EnvValue::SecretRef { .. }))
                    .map(|binding| binding.name.clone())
                    .collect()
            })
            .unwrap_or_default();

        // The first launch.
        let fixture = LaunchFixture::new(Vec::new()).await?;
        let session_id = fixture.create_session(software, Some(provider.clone())).await?;
        fixture.executor.start_task(&session_id).await?;
        wait_for_launcher_pid(fixture.launcher_dir.path()).await?;
        let first_args = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?;
        let first_env: Vec<(String, String)> =
            std::fs::read_to_string(fixture.launcher_dir.path().join("env"))?
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();

        // The dormant relaunch of the same session.
        let agent_type = ah_core::AgentType::from_software(software)
            .with_context(|| format!("{software:?} has an agent type"))?;
        let mut config = ah_core::AgentLaunchConfig::new_for_fork(
            agent_type,
            fixture.workspace_path.clone(),
            fixture.workspace_path.join("session"),
        )
        .with_resume_identifier("0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b");
        let relaunch_resumes_an_id = resumed_agent_cli_args(&config).is_ok();
        if !relaunch_resumes_an_id {
            // The registry cannot resume this software from a session Agent
            // Harbor holds (agy: no session writer for its classified entry),
            // so its relaunch is a fresh launch that replays the prompts.
            config.resume_mode = false;
            config.resume_identifier = None;
            config.replay_turns = vec!["hello".to_string()];
        }
        let relaunch = fixture.executor.resumed_launch_inputs(&session_id, &config).await?;

        let persisted = fixture.persisted_text(&session_id).await?;
        let child_env = fixture.launcher_dir.path().join("env");
        let mut files = Vec::new();
        for root in [
            fixture.launcher_dir.path(),
            fixture._ah_home.path(),
            fixture._sockets.path(),
            fixture.workspace_path.as_path(),
        ] {
            files_under(root, &[child_env.as_path()], &mut files)?;
        }
        launches.push(SupportedLaunch {
            software,
            declared,
            session_id,
            first_args,
            first_env,
            relaunch,
            relaunch_resumes_an_id,
            persisted,
            files,
        });
    }
    anyhow::ensure!(
        launches.len() >= 3,
        "checked {} Supported software",
        launches.len()
    );
    Ok(launches)
}

#[cfg(target_os = "linux")]
impl SupportedLaunch {
    /// Whether `env` holds the canary, under a variable the recipe declares
    /// when it declares one.
    fn canary_in(&self, env: &[(String, String)]) -> bool {
        env.iter().any(|(name, value)| {
            value == CANARY_PROVIDER_KEY
                && (self.declared.is_empty() || self.declared.iter().any(|d| d == name))
        })
    }
}

/// Agent Session Supervision M2 deliverable 2 (no credential exposure,
/// `specs/Agent-Session-Supervision.md` §3.1 rule 1 and §6): for every
/// software with a Supported native recovery entry, neither the REST first
/// launch's argv nor the dormant relaunch's argv carries the session's
/// provider key, which any local user can read from a process's command line;
/// the key reaches the launched process in its environment instead, under the
/// variable the registry entry's resume recipe declares when it declares one
/// (`CURSOR_API_KEY` for Cursor CLI).
///
/// The launcher is the recording stand-in `ah` of [`LaunchFixture`] (see the
/// module header for why); the launches are [`launch_every_supported_native_entry`].
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_supported_launch_argv_carries_no_credential()
-> anyhow::Result<()> {
    let mut failures = Vec::new();
    for launch in launch_every_supported_native_entry().await? {
        let software = launch.software;
        let declared = &launch.declared;
        if launch.first_args.contains(CANARY_PROVIDER_KEY) {
            failures.push(format!(
                "{software:?}: first-launch argv holds the key: {:?}",
                launch.first_args
            ));
        }
        if launch.first_args.lines().any(|arg| arg == "--llm-api-key") {
            failures.push(format!("{software:?}: first-launch argv has --llm-api-key"));
        }
        if !launch.canary_in(&launch.first_env) {
            failures.push(format!(
                "{software:?}: the key is not in the launched environment under {declared:?}"
            ));
        }
        let relaunch_args = &launch.relaunch.extra_cli_args;
        if relaunch_args.iter().any(|arg| arg.contains(CANARY_PROVIDER_KEY))
            || relaunch_args.iter().any(|arg| arg == "--llm-api-key")
        {
            failures.push(format!(
                "{software:?}: relaunch argv holds the key: {relaunch_args:?}"
            ));
        }
        if !relaunch_args.iter().any(|arg| arg == "--llm-api") {
            failures.push(format!(
                "{software:?}: the relaunch lost the provider endpoint: {relaunch_args:?}"
            ));
        }
        if !launch.canary_in(&launch.relaunch.env_vars) {
            failures.push(format!(
                "{software:?}: the key is not in the relaunch environment under {declared:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

/// A `tracing` writer that keeps everything written to it in memory.
#[cfg(target_os = "linux")]
#[derive(Clone, Default)]
struct CapturedLog(Arc<std::sync::Mutex<Vec<u8>>>);

#[cfg(target_os = "linux")]
impl std::io::Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("captured log lock poisoned"))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
    type Writer = CapturedLog;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Agent Session Supervision M2 deliverable 2, and §3 ("Logs, events, API
/// projections, and recovery messages never expose secret values"): for the
/// same launches as the argv test (every Supported native-CLI software,
/// Cursor CLI and agy among them, each first launch and dormant relaunch),
/// the canary provider key appears in no log output and in nothing
/// the launch wrote down, while it still reaches the child environment.
///
/// "Log output" is every `tracing` event at every level (TRACE and up) from
/// every thread of the test process: the subscriber is the process-global
/// default, because the multi-thread runtime runs the launch's tasks on
/// worker threads a thread-local default would miss. nextest runs each test
/// in its own process, so the global default is this test's alone; if one
/// is already installed the test fails rather than silently capturing
/// nothing. "Written down" is the durable supervision record (capsule column
/// and decoded row) and every regular file in the fixture's launcher, AH
/// home, socket and workspace directories except the child's recorded
/// environment.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_supported_launch_logs_carry_no_credential()
-> anyhow::Result<()> {
    let captured = CapturedLog::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|error| anyhow::anyhow!("installing the log capture: {error}"))?;

    let launches = launch_every_supported_native_entry().await?;
    let log = String::from_utf8_lossy(
        &captured.0.lock().map_err(|_| anyhow::anyhow!("captured log lock poisoned"))?,
    )
    .into_owned();
    let log_path = std::env::temp_dir().join(format!(
        "ah-rest-server-supported-launch-logs-{}.log",
        std::process::id()
    ));
    std::fs::write(&log_path, &log)?;

    let mut failures = Vec::new();
    // Vacuity guard: both relaunch shapes are covered. Claude Code's relaunch
    // resumes the recorded id through its seeded resume recipe. Cursor CLI's
    // and agy's are prompt replays: neither is an AHR import target, so the
    // registry has no seeded resume for a session Agent Harbor holds, and the
    // REST relaunch replays the prompts. (Cursor CLI's native-id resume
    // recipe, `--resume <id>` with the key as `CURSOR_API_KEY`, is rendered
    // with a canary credential by `resume_argv_golden` in
    // `ah-recovery-capability`.)
    for (software, resumes) in [
        (AgentSoftware::Claude, true),
        (AgentSoftware::CursorCli, false),
        (AgentSoftware::AntiGravity, false),
    ] {
        let launch = launches
            .iter()
            .find(|launch| launch.software == software)
            .with_context(|| format!("{software:?} was launched"))?;
        anyhow::ensure!(
            launch.relaunch_resumes_an_id == resumes,
            "{software:?}'s relaunch resumes an id: {}, expected {resumes}",
            launch.relaunch_resumes_an_id
        );
    }
    for launch in &launches {
        let software = launch.software;
        // Controls: the key really was in this launch, and the capture really
        // saw this launch's provider configuration being logged (an INFO
        // event of `apply_session_llm_provider`, once per launch and relaunch).
        if !launch.canary_in(&launch.first_env) || !launch.canary_in(&launch.relaunch.env_vars) {
            failures.push(format!(
                "{software:?}: control: the key is not in the child environment"
            ));
        }
        let configured = log
            .lines()
            .filter(|line| {
                line.contains("Configured LLM provider environment variables for agent")
                    && line.contains(&launch.session_id)
            })
            .count();
        if configured < 2 {
            failures.push(format!(
                "{software:?}: control: the capture saw {configured} provider-configuration \
                 events of session {}, expected the first launch's and the relaunch's",
                launch.session_id
            ));
        }
        if !launch.files.iter().any(|(path, _)| path.ends_with("args")) {
            failures.push(format!(
                "{software:?}: control: the launcher's recorded argv was not scanned"
            ));
        }
        if launch.persisted.contains(CANARY_PROVIDER_KEY) {
            failures.push(format!(
                "{software:?}: the durable supervision record holds the key"
            ));
        }
        for (path, contents) in &launch.files {
            if contents.contains(CANARY_PROVIDER_KEY) {
                failures.push(format!("{software:?}: {} holds the key", path.display()));
            }
        }
    }
    for line in log.lines().filter(|line| line.contains(CANARY_PROVIDER_KEY)) {
        failures.push(format!("a log event holds the key: {line}"));
    }
    assert!(
        failures.is_empty(),
        "{failures:#?}\nfull log: {} ({} bytes)",
        log_path.display(),
        log.len()
    );
    Ok(())
}

/// M4 deliverable 8 (`specs/Agent-Session-Supervision.md` §3, §7.5, SS-13;
/// `specs/Live-Upgrades.md` § Which Binaries a Restart Uses): a target launch
/// of an open obligation runs the launch the ledger pins, not what the
/// server's configuration resolves after the first launch, and only an
/// admitted profile transition changes it.
///
/// The first launch is the real `start_task` with a stand-in `claude`
/// (`AH_CLAUDE_BINARY`, as the module comment explains). After it, the
/// server's configuration names another `claude` of the same version (an
/// install elsewhere). Each target launch below is prepared as one is: the
/// real probe (`ah_agents::recovery_probe::probe`) of the executable the
/// launch's own resolution finds in the launch's environment, decided by the
/// real `admission_capability`, projected onto the recorded capsule, and
/// checked against the spec read back from the ledger. The relaunch that would
/// spawn it is milestone M5's; the probes are real processes of the binaries
/// a launch would run.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn test_session_supervision_target_launch_consumes_the_pinned_launch_spec()
-> anyhow::Result<()> {
    use ah_domain_types::{
        ContinuationOperationEvidence, ContinuationOperationKind, ContinuationOperationState,
        ExecutorSelector, ExecutorSessionAssignment, Initiator, InitiatorKind,
        SessionContinuationOperation, TargetExecutionProfile,
    };
    use ah_session_supervision::{
        AGENT_EXECUTABLE_PATH_SETTING, AGENT_EXECUTABLE_SETTING, ContinuationLaunchBasis,
        ContinuationLaunchError, ContinuationLaunchSpec, PreparedTargetLaunch, TargetLaunchRefusal,
        continuation_launch_spec,
    };

    let agents = tempfile::tempdir()?;
    // Same version, different bytes: only the digest tells them apart.
    let stand_in = |name: &str, version: &str| -> anyhow::Result<PathBuf> {
        let path = agents.path().join(name);
        ah_test_process_tree::write_executable(
            &path,
            format!("#!/bin/sh\n# {name}\necho '{version} (Claude Code)'\n"),
        )?;
        Ok(std::fs::canonicalize(path)?)
    };
    let original = stand_in("claude-original", "2.1.312")?;
    let ambient = stand_in("claude-ambient", "2.1.312")?;

    let fixture = LaunchFixture::new(vec![(
        "AH_CLAUDE_BINARY".to_string(),
        original.display().to_string(),
    )])
    .await?;
    let session_id = fixture.create_session(AgentSoftware::Claude, None).await?;
    fixture.executor.start_task(&session_id).await?;
    wait_for_launcher_pid(fixture.launcher_dir.path()).await?;
    let obligation = fixture.obligation(&session_id).await?;
    let capsule = obligation.launch_capsule.clone().expect("a persisted launch capsule");
    assert_eq!(
        capsule.policy_settings.get(AGENT_EXECUTABLE_PATH_SETTING),
        Some(&original.display().to_string()),
        "the first launch records the canonical path of the agent it probed"
    );
    // The first launch's capsule is its own record of the admission's
    // generation and epoch, named current (§3 "Launch capsules").
    let first_key = ah_local_db::LaunchCapsuleKey {
        profile_generation: obligation.profile_generation,
        execution_epoch: obligation.execution_epoch,
    };
    assert_eq!(obligation.current_capsule, Some(first_key));
    let current = fixture
        .obligations()
        .current_launch_capsule(&obligation)
        .await?
        .expect("the first launch's capsule record");
    assert_eq!(current.key(), Some(first_key));
    assert_eq!(
        current.capsule, capsule,
        "the record holds the capsule the obligation holds"
    );

    // A target launch prepared in `environment`, as the launch would record
    // it, with `model` as its model selection.
    let prepare = |environment: Vec<(String, String)>, model: Option<String>| {
        let base = obligation.clone();
        let mut projected = capsule.clone();
        async move {
            let environment = ah_agents::recovery_probe::LaunchEnvironment {
                set: environment,
                removed: Vec::new(),
            };
            let spec = ah_recovery_capability::registry()
                .probe_plan(
                    AgentSoftware::Claude,
                    ah_recovery_capability::Backend::NativeCli,
                )
                .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
            let outcome = ah_agents::recovery_probe::probe(
                AgentSoftware::Claude,
                ah_recovery_capability::Backend::NativeCli,
                spec,
                &environment,
                None,
            )
            .await;
            let executable =
                ah_agents::recovery_probe::launch_executable(AgentSoftware::Claude, &environment)
                    .expect("the launch resolves an executable");
            let executable = std::fs::canonicalize(executable)?;
            let digest = ah_agents::recovery_probe::executable_digest(&executable)
                .await
                .map_err(|error| anyhow::anyhow!(error))?;
            let capability = ah_session_supervision::admission_capability(
                AgentSoftware::Claude,
                ah_recovery_capability::Backend::NativeCli,
                Ok(&outcome),
                "",
            )
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
            .with_agent_executable_path(&executable.to_string_lossy(), &digest);
            projected.policy_settings.extend(capability.policy_settings());
            if let Some(model) = model {
                projected.model = model.into();
            }
            let integration = base.integration_kind.clone().unwrap_or_default();
            anyhow::Ok((
                outcome,
                executable,
                capability.agent_version_constraint,
                integration,
                projected,
            ))
        }
    };
    let check = |spec: &ContinuationLaunchSpec,
                 constraint: &str,
                 integration: &str,
                 projected: &ah_local_db::RedactedLaunchCapsule| {
        spec.check(&PreparedTargetLaunch {
            agent_software: AgentSoftware::Claude,
            integration_kind: integration,
            agent_version_constraint: constraint,
            capsule: projected,
        })
    };
    let store = fixture.obligations();

    // 1. An automatic relaunch reads the recorded capsule.
    let spec = continuation_launch_spec(&store, &session_id, None).await?;
    assert!(matches!(
        spec.basis,
        ContinuationLaunchBasis::RecordedCapsule {
            ref capsule_revision,
            profile_generation,
            execution_epoch,
        } if *capsule_revision == capsule.revision
            && profile_generation == first_key.profile_generation
            && execution_epoch == Some(first_key.execution_epoch)
    ));
    let pinned = spec.agent_executable.clone().expect("a relaunch pins the agent executable");
    assert_eq!(
        pinned.path.as_deref(),
        Some(original.to_string_lossy().as_ref())
    );
    assert_eq!(spec.agent_version_constraint, "=2.1.312");

    // 2. Prepared from the server's configuration as it is now, the relaunch
    // would run another executable: refused, naming the agent identity.
    let (_, executable, constraint, integration, projected) = prepare(
        vec![(
            "AH_CLAUDE_BINARY".to_string(),
            ambient.display().to_string(),
        )],
        None,
    )
    .await?;
    assert_eq!(
        executable, ambient,
        "vacuity: the ambient launch resolves the other file"
    );
    let drift = check(&spec, &constraint, &integration, &projected)
        .expect_err("a relaunch must not follow the ambient agent");
    let fields: Vec<_> = drift.fields.iter().map(|field| field.field).collect();
    assert_eq!(
        fields,
        vec![AGENT_EXECUTABLE_SETTING, AGENT_EXECUTABLE_PATH_SETTING],
        "only the agent executable drifted: {drift}"
    );
    assert!(drift.agent_identity_drifted());
    assert!(drift.to_string().contains("only an admitted profile or version transition"));

    // 3. Pointed at the recorded executable (the agent's own override
    // variable), the same relaunch runs the pinned binary and passes.
    let variable =
        ah_agents::recovery_probe::launch_executable_override_variable(AgentSoftware::Claude)
            .expect("claude resolves from a local executable");
    let pinned_path = pinned.path.clone().expect("a recorded path");
    let (outcome, executable, constraint, integration, projected) =
        prepare(vec![(variable.to_string(), pinned_path.clone())], None).await?;
    assert_eq!(executable, original);
    assert!(
        matches!(&outcome, ah_recovery_capability::ProbeOutcome::Succeeded { version_output, .. }
            if version_output.starts_with("2.1.312")),
        "the pinned executable ran and answered its version: {outcome:?}"
    );
    check(&spec, &constraint, &integration, &projected)
        .map_err(|drift| anyhow::anyhow!("{drift}"))?;

    // 4. The same executable with another model is not the pinned launch.
    let (_, _, constraint, integration, projected) = prepare(
        vec![(variable.to_string(), pinned_path.clone())],
        Some("ambient-model".to_string()),
    )
    .await?;
    let drift = check(&spec, &constraint, &integration, &projected)
        .expect_err("a relaunch keeps the recorded model");
    assert_eq!(
        drift.fields.iter().map(|field| field.field).collect::<Vec<_>>(),
        vec!["model"]
    );

    // 5. An admitted, open profile transition (SS-13: admitted requests enter
    // `preflight`) is the one thing that changes the launch: its target runs
    // the other executable and another model.
    let executor_id = obligation.executor_id.clone().expect("a launched obligation's executor");
    // A target profile names its runtime payload (the fixture's first launch
    // is a development runtime, which names none).
    let target_payload = ah_local_db::ActivationPayloadIdentity {
        component: "ah-runtime".to_string(),
        version: "m4-d8-target".to_string(),
        root: agents.path().join("runtime").display().to_string(),
        source: ah_local_db::ActivationPayloadSource::ActivationStoreVersion,
    };
    let target_profile = TargetExecutionProfile {
        agent_software: AgentSoftware::Claude,
        version_constraint: "=2.1.312".to_string(),
        integration: integration.clone(),
        recovery_capability_revision: obligation.capability_revision.clone().unwrap_or_default(),
        model: "transition-model".to_string(),
        provider_account_reference: capsule.provider_account_reference.clone(),
        sandbox_policy_digest: capsule.sandbox_policy_digest.clone(),
        approval_policy_digest: capsule.approval_policy_digest.clone(),
        tool_policy_digest: capsule.tool_policy_digest.clone(),
        network_policy_digest: capsule.network_policy_digest.clone(),
        filesystem_policy_digest: capsule.filesystem_policy_digest.clone(),
        secret_policy_digest: capsule.secret_policy_digest.clone(),
        resource_policy_digest: capsule.resource_policy_digest.clone(),
        activation_payloads: vec![target_payload.clone()],
        executor: ExecutorSelector::Current,
        import_mode: capsule.import_mode,
        context_policy: capsule.context_policy.clone(),
    };
    let root = format!("m4-d8-transition-{session_id}");
    let effects = ah_local_db::ContinuationEffectIds::derive(&TenantContext::default(), &root, 1)?;
    let initiator = Initiator {
        kind: InitiatorKind::Developer,
        principal_id: "developer:test".to_string(),
        session_id: Some(session_id.clone()),
        granted_scope: "session.continue".to_string(),
        request_channel: "rest".to_string(),
        causation_event_id: format!("event:{session_id}:transition"),
    };
    let requested = SessionContinuationOperation::new(
        effects.operation_id.clone(),
        &session_id,
        obligation.execution_epoch,
        ContinuationOperationKind::ProfileTransition,
        initiator,
        target_profile,
    )?;
    let mut operation = requested.clone();
    operation.transition_to(
        ContinuationOperationState::Preflight,
        ContinuationOperationEvidence {
            resolved_target_executor_id: Some(executor_id.clone()),
            target_assignment_intent_id: Some(effects.target_assignment_id.clone()),
            target_resource_intent_ids: effects.resource_intent_ids.clone(),
            ..Default::default()
        },
    )?;
    store
        .admit_continuation(&ah_local_db::ContinuationAdmission {
            operation,
            approval: None,
            target_profile_generation: obligation.profile_generation + 1,
            root_idempotency_key: root.clone(),
            target_assignment: Some(ExecutorSessionAssignment::new(
                effects.target_assignment_id.clone(),
                &session_id,
                &executor_id,
                obligation.profile_generation + 1,
                obligation.execution_epoch + 1,
                effects.resource_intent_ids.clone(),
            )?),
            target_resource_plans: vec![ah_local_db::ResourceIntentPlan {
                branch_id: format!("branch-m4-d8-{session_id}"),
                provider: ah_local_db::ResourceProvider::Devcontainer,
                resource_kind: "replacement-runtime".to_string(),
                planned_name: format!("m4-d8-target-{session_id}"),
                idempotency_token: effects.resource_intent_ids[0].clone(),
            }],
            fork: None,
        })
        .await?;
    let transition =
        continuation_launch_spec(&store, &session_id, Some(&effects.operation_id)).await?;
    assert_eq!(
        transition.profile_generation,
        obligation.profile_generation + 1
    );
    assert!(transition.agent_executable.is_none());
    let (_, _, constraint, integration, mut projected) = prepare(
        vec![(
            "AH_CLAUDE_BINARY".to_string(),
            ambient.display().to_string(),
        )],
        Some("transition-model".to_string()),
    )
    .await?;
    projected.activation_payloads = vec![target_payload.clone()];
    check(&transition, &constraint, &integration, &projected)
        .map_err(|drift| anyhow::anyhow!("the admitted transition's target: {drift}"))?;
    // The same prepared launch without the transition is still refused.
    let drift = check(&spec, &constraint, &integration, &projected)
        .expect_err("without the transition the ambient agent and model are refused");
    assert!(drift.agent_identity_drifted());
    assert!(drift.fields.iter().any(|field| field.field == "model"));
    // And the transition does not admit a model its profile does not name.
    let drift = check(
        &transition,
        &constraint,
        &integration,
        &capsule_with_model(&projected, "ambient-model"),
    )
    .expect_err("the transition pins its target model");
    assert_eq!(
        drift.fields.iter().map(|field| field.field).collect::<Vec<_>>(),
        vec!["model"]
    );

    // 6. A transition that is not admitted, not open, not this obligation's
    // or not bound to its current generation changes nothing.
    let stored = store
        .get_continuation(&effects.operation_id)
        .await?
        .expect("the admitted operation");
    let mut not_admitted = stored.clone();
    not_admitted.operation = requested;
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&obligation, Some(&current), Some(&not_admitted)),
        Err(TargetLaunchRefusal::OperationNotAdmitted {
            state: ContinuationOperationState::Requested,
            ..
        })
    ));
    let mut wrong_generation = stored.clone();
    wrong_generation.target_profile_generation = obligation.profile_generation + 2;
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&obligation, Some(&current), Some(&wrong_generation)),
        Err(TargetLaunchRefusal::WrongTargetGeneration { .. })
    ));
    let mut advanced = obligation.clone();
    advanced.execution_epoch += 1;
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&advanced, Some(&current), Some(&stored)),
        Err(TargetLaunchRefusal::StaleOperationEpoch { .. })
    ));
    let mut other = obligation.clone();
    other.session_id = format!("{session_id}-other");
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&other, Some(&current), Some(&stored)),
        Err(TargetLaunchRefusal::OperationForAnotherSession { .. })
    ));
    assert!(matches!(
        continuation_launch_spec(&store, &session_id, Some("no-such-operation")).await,
        Err(ContinuationLaunchError::Refused(
            TargetLaunchRefusal::UnknownOperation { .. }
        ))
    ));

    // 7. The recorded executable replaced in place (an `npm -g` style
    // upgrade): its path still resolves, its bytes are not the recorded ones,
    // and the relaunch is refused rather than run (Live-Upgrades OD-12 moves
    // such a session only through a version transition).
    ah_test_process_tree::write_executable(
        &original,
        "#!/bin/sh\n# replaced in place\necho '2.1.312 (Claude Code)'\n",
    )?;
    let (_, executable, constraint, integration, projected) =
        prepare(vec![(variable.to_string(), pinned_path)], None).await?;
    assert_eq!(executable, original);
    let drift = check(&spec, &constraint, &integration, &projected)
        .expect_err("a replaced recorded executable is not the recorded agent");
    assert_eq!(
        drift.fields.iter().map(|field| field.field).collect::<Vec<_>>(),
        vec![AGENT_EXECUTABLE_SETTING]
    );
    Ok(())
}

/// `capsule` with its model selection replaced by `model`.
#[cfg(target_os = "linux")]
fn capsule_with_model(
    capsule: &ah_local_db::RedactedLaunchCapsule,
    model: &str,
) -> ah_local_db::RedactedLaunchCapsule {
    let mut changed = capsule.clone();
    changed.model = model.to_string().into();
    changed
}

/// A task's prompt reaches the launcher the executor starts as text: the
/// launched command reads it as its prompt, whatever it says, and the
/// session's sandbox flags, model and workspace stay as the executor built
/// them, with nothing handed to the agent's own command line. The task is
/// stored as `POST /api/v1/tasks` stores it, the executor starts it, and the
/// command line the stand-in `ah` received is read by the real `ah` parser.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_task_prompt_reaches_the_launcher_as_text() -> anyhow::Result<()> {
    use clap::CommandFactory as _;
    for prompt in [
        "--",
        "--no-sandbox",
        "--model=x",
        "--sandbox-profile=disabled",
        "-p",
        "-x",
        "fix the failing test",
    ] {
        let fixture = LaunchFixture::new(Vec::new()).await?;
        let mut request = make_request();
        request.prompt = prompt.to_string();
        request.workspace_path = Some(fixture.workspace_path.to_string_lossy().into_owned());
        request.working_copy_mode = Some("in_place".to_string());
        request.sandbox = Some(SandboxConfig {
            allow_network: Some(false),
            ..SandboxConfig::default()
        });
        let session_id = fixture.store.create_session(&request).await?.pop().expect("a session");
        fixture.executor.start_task(&session_id).await?;
        wait_for_launcher_pid(fixture.launcher_dir.path()).await?;

        let received = std::fs::read_to_string(fixture.launcher_dir.path().join("args"))?;
        let received: Vec<String> = received.lines().map(str::to_string).collect();
        // The recorder runs the agent command after its `--`; that command's
        // first word is the `ah` binary.
        let separator = received
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or_else(|| panic!("the recorder's `--`: {received:?}"));
        let mut argv = vec!["ah".to_string()];
        argv.extend(received[separator + 2..].iter().cloned());
        let parse_argv = argv.clone();
        let mut matches =
            ah_core::async_entrypoint::run_on_entrypoint_stack("ah-cli-parse", move || {
                ah_cli::Cli::command().try_get_matches_from(parse_argv)
            })
            .expect("spawn the ah CLI parse thread")
            .unwrap_or_else(|error| panic!("prompt {prompt:?} is refused: {error}\nargv={argv:?}"));
        assert_eq!(matches.subcommand_name(), Some("claude"), "argv={argv:?}");
        let launcher = matches.remove_subcommand().expect("the launcher").1;
        let text = |id: &str| launcher.try_get_one::<String>(id).ok().flatten().cloned();
        assert_eq!(
            text("prompt").or_else(|| text("prompt_text")).as_deref(),
            Some(prompt),
            "prompt {prompt:?} must arrive as the prompt; argv={argv:?}"
        );
        assert_eq!(text("sandbox_profile"), None, "argv={argv:?}");
        assert_eq!(text("sandbox"), None, "argv={argv:?}");
        assert_eq!(
            launcher.try_get_one::<bool>("no_sandbox").ok().flatten().copied(),
            Some(false),
            "prompt {prompt:?} must leave the sandbox selection as built; argv={argv:?}"
        );
        assert_eq!(
            launcher.try_get_one::<bool>("allow_network").ok().flatten().copied(),
            Some(false),
            "prompt {prompt:?} must leave the session's sandbox flags as built; argv={argv:?}"
        );
        assert_eq!(text("model").as_deref(), Some("sonnet"), "argv={argv:?}");
        assert_eq!(
            launcher.try_get_one::<std::path::PathBuf>("cwd").ok().flatten().cloned(),
            Some(fixture.workspace_path.clone()),
            "argv={argv:?}"
        );
        // The one native argument pair the executor itself may append: the
        // fixed native session id of an agent whose capability entry names
        // one (`fixed_native_session_id`).
        let passthrough: Vec<String> = launcher
            .try_get_many::<String>("extra_args")
            .ok()
            .flatten()
            .map(|values| values.cloned().collect())
            .unwrap_or_default();
        let fixed_session_id = passthrough.len() == 2
            && passthrough[0] == "--session-id"
            && !passthrough[1].starts_with('-');
        assert!(
            passthrough.is_empty() || fixed_session_id,
            "prompt {prompt:?} must not hand arguments to the agent's own command line; argv={argv:?}"
        );
    }
    Ok(())
}

/// The first launch with a third-party Extension: in the task's folder itself and
/// under an envelope with `--cloud` it is refused, says what to write, and leaves
/// no file in the folder. In a Git worktree it starts, and the Extension's MCP
/// server is configured in the worktree only.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_first_launch_with_a_third_party_extension_leaves_nothing_in_a_shared_folder()
-> anyhow::Result<()> {
    let home = home_with_an_unsigned_extension()?;
    give_it_an_mcp_program(home.path())?;
    // The launch asks the agent for its version: a stand-in answers.
    let codex = home.path().join("codex");
    ah_test_process_tree::write_executable(&codex, "#!/bin/sh\necho 'codex-cli 0.167.1'\n")?;
    let _codex = EnvVarGuard::set("AH_CODEX_BINARY", &codex);
    for (mode, flag, starts) in [
        ("in_place", "--no-auto-update", false),
        ("", "--no-auto-update", false),
        ("git_worktree", "--cloud", false),
        ("git_worktree", "--no-auto-update", true),
    ] {
        let case = format!("the mode {mode:?} under {flag}");
        let agent = codex.display().to_string();
        let fixture = LaunchFixture::new(vec![("AH_CODEX_BINARY".to_string(), agent)]).await?;
        let _home = EnvVarGuard::set("AH_HOME", home.path());
        fixture.init_git_workspace()?;
        let mut request = limited_request(&fixture.workspace_path);
        request.working_copy_mode = Some(mode.to_string());
        request.agents[0].agent.software = AgentSoftware::Codex;
        let envelope = serde_json::json!({ "sandbox": true, "launcherFlags": [flag] });
        let id =
            session_under_an_envelope(&fixture.db, &fixture.store, &request, &envelope).await?;
        let outcome = fixture.executor.start_task(&id).await;
        let shared = fixture.workspace_path.join(".codex/config.toml");
        assert!(!shared.exists(), "{case}: a file in the shared folder");
        if starts {
            outcome?;
            wait_for_launcher_pid(fixture.launcher_dir.path()).await?;
            let session = fixture.store.get_session(&id).await?.expect("the session").session;
            let own = Path::new(&session.workspace.mount_path).join(".codex/config.toml");
            assert!(own.exists(), "{case}: {} is missing", own.display());
        } else {
            let error = outcome.err().map(|error| format!("{error:#}")).unwrap_or_default();
            assert!(
                error.contains("[\"unsigned\"] are third-party"),
                "{case}: not refused: {error}"
            );
            assert!(
                error.contains("(`working_copy_mode` \"git_worktree\")"),
                "{case}: what to write: {error}"
            );
        }
    }
    Ok(())
}

/// The launch looks at the folder that it got, not only at the mode: where making a
/// Git worktree gives the task's own folder back, a third-party Extension is refused
/// and leaves no file in it.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_first_launch_that_gets_no_folder_of_its_own_is_refused() -> anyhow::Result<()> {
    let home = home_with_an_unsigned_extension()?;
    give_it_an_mcp_program(home.path())?;
    let codex = home.path().join("codex");
    ah_test_process_tree::write_executable(&codex, "#!/bin/sh\necho 'codex-cli 0.167.1'\n")?;
    let _codex = EnvVarGuard::set("AH_CODEX_BINARY", &codex);
    let agent = codex.display().to_string();
    let fixture = LaunchFixture::new(vec![("AH_CODEX_BINARY".to_string(), agent)]).await?;
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    fixture.init_git_workspace()?;
    std::fs::write(
        fixture.launcher_dir.path().join("branch-create-same-folder"),
        "",
    )?;
    // The task's folder is a linked worktree itself.
    let shared = home.path().join("shared");
    let status = std::process::Command::new("git")
        .args(["worktree", "add", "-q", "--detach"])
        .arg(&shared)
        .current_dir(&fixture.workspace_path)
        .status()?;
    anyhow::ensure!(status.success(), "a worktree for the task");
    let mut request = limited_request(&shared);
    request.agents[0].agent.software = AgentSoftware::Codex;
    let envelope = serde_json::json!({ "sandbox": true, "launcherFlags": ["--no-auto-update"] });
    let id = session_under_an_envelope(&fixture.db, &fixture.store, &request, &envelope).await?;
    let outcome = fixture.executor.start_task(&id).await;
    assert!(
        !shared.join(".codex/config.toml").exists(),
        "a file in the task's folder"
    );
    let error = outcome.err().map(|error| format!("{error:#}")).unwrap_or_default();
    assert!(
        error.contains("[\"unsigned\"] are third-party"),
        "not refused: {error}"
    );
    assert!(
        fixture.launcher_dir.path().join("branch-create-args").exists(),
        "vacuity: refused before the folder was made"
    );
    Ok(())
}
