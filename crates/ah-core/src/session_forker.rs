// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session forking workflow for Agent Harbor.
//!
//! This module provides the [`SessionForker`] orchestrator that enables users to branch
//! from any snapshot point and continue in a new direction. The forking workflow involves:
//!
//! 1. **Restoring filesystem state** - Create a writable workspace from a snapshot
//! 2. **Generating trimmed session file** - Produce a session file up to the fork point,
//!    under the fork's own fresh session ID
//! 3. **Injecting the queued messages** - Append each as its own user turn, except
//!    that an agent which is resumed takes the last one as its launch prompt
//!    ([`AgentLaunchConfig::pending_turn`]) rather than as a turn in the file
//! 4. **Preparing launch configuration** - Generate the configuration to resume the agent
//!
//! # Architecture
//!
//! The `SessionForker` acts as an orchestrator that coordinates between:
//! - [`FsSnapshotProvider`] - For filesystem snapshot operations
//! - [`AgentSessionWriter`] - For agent-specific session file generation
//!
//! Each agent type (Claude Code, Codex, Goose, etc.) has its own session file format
//! and storage location. The `SessionForker` maintains a registry of session writers
//! and delegates to the appropriate one based on the agent type.
//!
//! # Session Paths by Agent Type
//!
//! - **Claude Code**: `~/.claude/projects/<encoded-path>/<session-id>.jsonl`
//! - **Codex**: `~/.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<uuid>.jsonl`
//! - **Goose**: `<goose data dir>/sessions/sessions.db` (SQLite; platform-specific,
//!   see [`crate::agent_paths::goose_sessions_db_path`])
//! - **OpenCode**: `~/.local/share/opencode/opencode.db` (SQLite)
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_core::{SessionForker, AgentType, ObservedEventTimeline};
//! use ah_fs_snapshots_traits::{FsSnapshotProvider, SnapshotRef, WorkingCopyMode};
//! use std::sync::Arc;
//!
//! // Create forker with snapshot provider
//! let provider: Arc<dyn FsSnapshotProvider> = // ...
//! let mut forker = SessionForker::new(provider);
//!
//! // Register session writers for supported agents
//! forker.register_writer(AgentType::ClaudeCode, Arc::new(ClaudeCodeSessionWriter::for_forks()));
//!
//! // Fork a session from a snapshot
//! let forked = forker.fork_session(
//!     &snapshot_ref,
//!     &timeline,
//!     5, // Fork from event 5
//!     "Please continue with a different approach.",
//!     AgentType::ClaudeCode,
//! ).await?;
//!
//! // Launch the agent with the forked session
//! println!("Workspace ready at: {:?}", forked.workspace.exec_path);
//! println!("Session file at: {:?}", forked.session_file_path);
//! ```
//!
//! # References
//!
//! - Claude Code session format: `crates/ah-agents/src/claude_code/session_writer.rs`
//! - Filesystem snapshot traits: `crates/ah-fs-snapshots-traits/src/lib.rs`

use crate::AgentType;
use crate::observed_events::{ObservedEventKind, ObservedEventTimeline};
use crate::session_writer::{AgentSessionWriter, SessionFileContent, SessionFileIdentity};
use ah_credentials::config::{DisjointRepoPolicyError, DisjointRepoPolicyKind};
use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
use ah_execution_profiles::ContractError;
use ah_execution_profiles::session_policy::{RepoLlmPolicyInputs, resolve_session_llm_policy};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use uuid::Uuid;

/// Async override for production substrates whose branch allocation must first
/// commit durable ownership state. Providers without a write-ahead requirement
/// continue through the forker's direct provider call.
pub type SessionWorkspaceBrancher = Arc<
    dyn Fn(
            SnapshotRef,
            WorkingCopyMode,
        ) -> Pin<
            Box<
                dyn std::future::Future<Output = ah_fs_snapshots_traits::Result<PreparedWorkspace>>
                    + Send,
            >,
        > + Send
        + Sync,
>;

const GROK_HOME_DIR: &str = ".grok";
const GROK_SESSIONS_DIR: &str = "sessions";
const GROK_CHAT_HISTORY_FILE: &str = "chat_history.jsonl";

const GEMINI_DIR: &str = ".gemini";

/// File name of an AntiGravity fork's transcript: the complete transcript
/// `agy` writes (`transcript_full.jsonl`), because the session writer elides
/// nothing. Equal to `ah_agents::agy_session::source::TRANSCRIPT_FULL_FILE_NAME`
/// (asserted by a test in `ah-agents`, which ah-core cannot depend on).
pub const ANTIGRAVITY_FORK_TRANSCRIPT_FILE_NAME: &str = "transcript_full.jsonl";
const GEMINI_PROJECTS_FILE: &str = "projects.json";
const GEMINI_PROJECT_ROOT_FILE: &str = ".project_root";

/// Prepare Gemini CLI's native per-project session-discovery layout.
///
/// Gemini resumes a conversation by ID (`--resume <session-id>`). It resolves
/// that ID by consulting `$HOME/.gemini/projects.json`, then scanning
/// `$HOME/.gemini/tmp/<project-slug>/chats/session-*.jsonl`. It registers
/// `project_path` in `home`'s registry, reusing the project's slug when it is
/// registered and claiming a free one otherwise, and leaves every other
/// project's registration alone, so `home` may be a Gemini home in use (the
/// launcher carries a resumed fork into the agent's own home this way).
///
/// The registry and `.project_root` ownership markers mirror Gemini CLI's
/// `ProjectRegistry` implementation, and are therefore keyed by
/// [`crate::agent_paths::gemini_project_key`] — case-folded on Windows — rather
/// than by `project_path` verbatim. The returned path is ready for the caller to
/// create after this function has installed the registry state.
pub fn prepare_gemini_session_path(
    home: &Path,
    project_path: &Path,
    session_id: &str,
    started_at: DateTime<Utc>,
) -> std::io::Result<PathBuf> {
    if !home.is_absolute() || !project_path.is_absolute() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "Gemini HOME and project path must be absolute",
        ));
    }

    // The registry key and both `.project_root` ownership markers are the ONE
    // spelling gemini's `ProjectRegistry` uses, which is case-folded on Windows.
    // Seeding any other spelling makes gemini's own lookup miss, so it claims a
    // fresh slug and `--resume <id>` never finds the session AH just wrote.
    // See [`crate::agent_paths::gemini_project_key`] — and note that it is
    // deliberately NOT the spelling the transcript's `projectHash` is taken
    // over, which is the real-cased cwd.
    let project = crate::agent_paths::gemini_project_key(project_path);
    let gemini_dir = home.join(GEMINI_DIR);
    let registry_path = gemini_dir.join(GEMINI_PROJECTS_FILE);
    std::fs::create_dir_all(&gemini_dir)?;

    // Gemini treats a missing or malformed registry as an empty map. Preserve
    // valid unknown top-level fields so newer CLIs can extend the file safely.
    let mut registry = match std::fs::read(&registry_path) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
            .unwrap_or_else(|_| json!({ "projects": {} })),
        Err(error) if error.kind() == ErrorKind::NotFound => json!({ "projects": {} }),
        Err(error) => return Err(error),
    };
    if !registry.is_object() {
        registry = json!({ "projects": {} });
    }
    if !registry.get("projects").is_some_and(serde_json::Value::is_object) {
        registry["projects"] = json!({});
    }

    let existing_slug = registry["projects"]
        .get(&project)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let used_slugs = registry["projects"]
        .as_object()
        .expect("projects object established above")
        .iter()
        .filter(|(registered_project, _)| registered_project.as_str() != project)
        .filter_map(|(_, slug)| slug.as_str().map(str::to_owned))
        .collect::<std::collections::HashSet<_>>();

    // Gemini's `claimNewSlug` slugifies `path.basename(normalizedPath)` — the
    // basename of the SAME normalized spelling that keys the registry, not of
    // whatever the caller passed in. Deriving it from a second spelling is how
    // the key and the slug drift apart.
    let base_slug = gemini_project_slug(Path::new(&project));
    let mut suffix = 0usize;
    let slug = loop {
        let candidate = existing_slug.clone().unwrap_or_else(|| {
            if suffix == 0 {
                base_slug.clone()
            } else {
                format!("{base_slug}-{suffix}")
            }
        });

        if !used_slugs.contains(&candidate)
            && gemini_slug_is_available(&gemini_dir, &candidate, &project)?
        {
            break candidate;
        }
        if existing_slug.is_some() {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                format!("Gemini project slug {candidate:?} is owned by another project"),
            ));
        }
        suffix += 1;
    };

    for base in [gemini_dir.join("tmp"), gemini_dir.join("history")] {
        let slug_dir = base.join(&slug);
        std::fs::create_dir_all(&slug_dir)?;
        write_gemini_project_marker(&slug_dir.join(GEMINI_PROJECT_ROOT_FILE), &project)?;
    }

    registry["projects"][&project] = serde_json::Value::String(slug.clone());
    write_json_atomically(&registry_path, &registry)?;

    let timestamp = started_at.format("%Y-%m-%dT%H-%M");
    let id_prefix = gemini_session_id_prefix(session_id);
    Ok(gemini_dir
        .join("tmp")
        .join(slug)
        .join("chats")
        .join(format!("session-{timestamp}-{id_prefix}.jsonl")))
}

fn gemini_project_slug(project_path: &Path) -> String {
    let basename = project_path.file_name().and_then(|name| name.to_str()).unwrap_or("project");
    let mut slug = String::new();
    let mut last_was_dash = false;
    for character in basename.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
            last_was_dash = false;
        } else if !last_was_dash && !slug.is_empty() {
            slug.push('-');
            last_was_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "project".to_string()
    } else {
        slug
    }
}

fn gemini_session_id_prefix(session_id: &str) -> String {
    let prefix = session_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .take(8)
        .collect::<String>();
    if prefix.is_empty() {
        "forked".to_string()
    } else {
        prefix
    }
}

fn gemini_slug_is_available(
    gemini_dir: &Path,
    slug: &str,
    normalized_project: &str,
) -> std::io::Result<bool> {
    for base in [gemini_dir.join("tmp"), gemini_dir.join("history")] {
        let marker = base.join(slug).join(GEMINI_PROJECT_ROOT_FILE);
        match std::fs::read_to_string(marker) {
            Ok(owner) if owner.trim() != normalized_project => return Ok(false),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

fn write_gemini_project_marker(path: &Path, normalized_project: &str) -> std::io::Result<()> {
    match std::fs::read_to_string(path) {
        Ok(owner) if owner.trim() == normalized_project => Ok(()),
        Ok(owner) => Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!(
                "Gemini project marker {} is owned by {}",
                path.display(),
                owner.trim()
            ),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
            file.write_all(normalized_project.as_bytes())?;
            file.sync_all()
        }
        Err(error) => Err(error),
    }
}

fn write_json_atomically(path: &Path, value: &serde_json::Value) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(ErrorKind::InvalidInput, "registry path has no parent")
    })?;
    let temp_path = parent.join(format!(".{GEMINI_PROJECTS_FILE}.{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp_path)?;
        let bytes = serde_json::to_vec_pretty(value)
            .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(&temp_path, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

/// Configuration for launching the forked agent.
///
/// Contains all information needed to spawn the agent process with the forked
/// session, including workspace path, session file location, and any additional
/// CLI arguments.
///
/// # Example
///
/// ```rust
/// use ah_core::{AgentLaunchConfig, AgentType};
/// use std::path::PathBuf;
///
/// let config = AgentLaunchConfig {
///     agent_type: AgentType::ClaudeCode,
///     workspace_path: PathBuf::from("/tmp/forked-workspace"),
///     session_file_path: Some(PathBuf::from("/tmp/forked-workspace/.claude/projects/-tmp-forked-workspace/0b5c3f2e-6a1d-4c2b-9f8e-3d7a1e5b9c40.jsonl")),
///     resume_identifier: None,
///     resume_mode: true,
///     replay_turns: Vec::new(),
///     pending_turn: Some("Continue from here".to_string()),
///     extra_args: vec!["--model".to_string(), "claude-sonnet-4-20250514".to_string()],
///     env_vars: Vec::new(),
///     recover_from_cwd: None,
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLaunchConfig {
    /// The type of agent to launch.
    pub agent_type: AgentType,

    /// Path to the workspace where the agent should run.
    /// This is typically the `exec_path` from a [`PreparedWorkspace`].
    pub workspace_path: PathBuf,

    /// Path to the session file (for --resume flag).
    /// If `None`, the agent will start a fresh session.
    pub session_file_path: Option<PathBuf>,

    /// Agent-native identifier to pass to the resume flag.
    ///
    /// Some agents resume by session ID rather than by file path. Grok Build is
    /// one such agent: its `--resume` flag takes the session UUID and resolves
    /// files from `$GROK_HOME/sessions/<encoded-cwd>/<session-uuid>/`.
    pub resume_identifier: Option<String>,

    /// Whether to use resume mode.
    /// When `true`, the agent should be launched with flags to resume from the session file.
    pub resume_mode: bool,

    /// The user turns to replay into the freshly launched agent, in order,
    /// when its state is restored by prompt replay rather than resume
    /// ([`RestoreMethod::Replay`]). Empty in resume mode.
    pub replay_turns: Vec<String>,

    /// The user turn the resumed agent receives as its launch prompt, in
    /// resume mode: the last of the turns injected at the fork point (the
    /// earlier ones are in the session file). It is not written to the session
    /// file, so the agent records it once, when it takes the turn.
    ///
    /// A resumed agent does not act on a trailing user turn it finds in its
    /// session: `codex exec resume <id>`, `claude -p --resume <id>`,
    /// `gemini --resume <id>` and `opencode run --session <id>` refuse to
    /// start without a prompt, and the interactive TUIs open the session and
    /// wait for input. So the turn is delivered as the prompt, which every
    /// launcher passes after the resume arguments ([`Self::to_cli_args`]
    /// carries only those). `None` when nothing was injected, and always
    /// `None` for a replay restore, whose turns are all in
    /// [`Self::replay_turns`].
    pub pending_turn: Option<String>,

    /// Additional CLI arguments to pass to the agent.
    /// These are appended to the base command line.
    pub extra_args: Vec<String>,

    /// Environment variables required for the generated session to be runnable.
    pub env_vars: Vec<(String, String)>,

    /// The working directory of the execution this launch continues, when it
    /// relaunches a session whose process was lost: the session's own
    /// workspace. The agent's transcript of that execution, under this
    /// directory's project key in the agent's home, can hold turns the
    /// session's recorded history (which the seeded session is written from)
    /// never received, so the launcher resumes the more complete of the two
    /// (`ah <agent> --resume-recover-cwd`;
    /// `ah_agents::resumed_session::recover_lost_claude_session`). `None` for
    /// a fork of a recorded moment, which continues exactly the history it
    /// was cut from.
    pub recover_from_cwd: Option<PathBuf>,
}

impl AgentLaunchConfig {
    /// Create a new launch configuration for forking.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The type of agent to launch
    /// * `workspace_path` - Path to the workspace directory
    /// * `session_file_path` - Path to the session file for resumption
    pub fn new_for_fork(
        agent_type: AgentType,
        workspace_path: PathBuf,
        session_file_path: PathBuf,
    ) -> Self {
        Self {
            agent_type,
            workspace_path,
            session_file_path: Some(session_file_path),
            resume_identifier: None,
            resume_mode: true,
            replay_turns: Vec::new(),
            pending_turn: None,
            extra_args: Vec::new(),
            env_vars: Vec::new(),
            recover_from_cwd: None,
        }
    }

    /// The launch configuration that resumes a session the forker wrote into
    /// `workspace_path` (the fork's working directory): resume mode over
    /// `session_file_path`, resumed by `resume_identifier` where the agent
    /// resumes by ID.
    ///
    /// It names no environment. The agent runs in the home its launcher gives
    /// it (the AH-managed agent home, or the caller's own with
    /// `--home-isolation host`), where its configuration and credentials are;
    /// pointing `HOME`, `CODEX_HOME`, `GROK_HOME` or the like at the workspace
    /// would cost the agent its authentication. The launcher instead carries
    /// the seeded session from `session_file_path` into that home before it
    /// starts the agent (`ah <agent> --resume-session-file`;
    /// `ah_agents::resumed_session`).
    ///
    /// It is a pure function of its inputs, so a caller that recorded them
    /// (a session branch, whose child is launched later) rebuilds exactly the
    /// configuration [`SessionForker::fork_session_with_messages`] returned.
    pub fn for_resumed_fork(
        agent_type: AgentType,
        workspace_path: PathBuf,
        session_file_path: PathBuf,
        resume_identifier: Option<String>,
    ) -> Self {
        let mut config = Self::new_for_fork(agent_type, workspace_path, session_file_path);
        config.resume_identifier = resume_identifier;
        config
    }

    /// The prompt the agent is launched with: the replayed turns for a replay
    /// restore ([`Self::replay_prompt`]), else the [`Self::pending_turn`] a
    /// resumed agent takes. `None` (launch without a prompt) when there is
    /// neither, or the turn is empty.
    pub fn launch_prompt(&self) -> Option<String> {
        self.replay_prompt()
            .or_else(|| self.pending_turn.clone())
            .filter(|prompt| !prompt.is_empty())
    }

    /// The prompt that replays [`Self::replay_turns`] into a fresh agent: the
    /// turns concatenated in order, or `None` when nothing is replayed.
    pub fn replay_prompt(&self) -> Option<String> {
        (!self.replay_turns.is_empty()).then(|| self.replay_turns.join("\n\n"))
    }

    /// Set the agent-native resume identifier.
    pub fn with_resume_identifier(mut self, identifier: impl Into<String>) -> Self {
        self.resume_identifier = Some(identifier.into());
        self
    }

    /// Add extra arguments to the configuration.
    ///
    /// # Arguments
    ///
    /// * `args` - Iterator of arguments to add
    pub fn with_extra_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.extra_args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Add an environment variable required for launching the forked agent.
    pub fn with_env_var(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_vars.push((key.into(), value.into()));
        self
    }

    /// The command line arguments that launch the agent over this
    /// configuration: the agent-native resume arguments
    /// ([`Self::resume_args`]), `--cwd <workspace>` for the launchers that
    /// take one, and [`Self::extra_args`].
    ///
    /// # Errors
    ///
    /// [`Self::resume_args`]'s: a configuration in resume mode whose resume
    /// the recovery capability registry cannot render is refused, never
    /// launched fresh or with a guessed spelling.
    pub fn to_cli_args(&self) -> Result<Vec<String>, ResumeArgsError> {
        let mut args = self.resume_args()?;

        // Gemini uses the child process working directory and does not expose
        // a `--cwd` option. Other launchers accept the explicit path flag.
        if !matches!(self.agent_type, AgentType::Gemini | AgentType::Copilot) {
            args.push("--cwd".to_string());
            args.push(self.workspace_path.to_string_lossy().to_string());
        }

        // Add any extra arguments
        args.extend(self.extra_args.clone());

        Ok(args)
    }

    /// The agent-native arguments that resume this configuration's session:
    /// the registry recipe's selection of the conversation
    /// (`ah_recovery_capability::LaunchRecipe::passthrough_args`), which an
    /// `ah <agent>` launcher hands the agent after its own `--` (`claude
    /// --resume <id>`, `codex resume <thread>`, `goose … --resume --session-id
    /// <id>`, `opencode --session <id>`). Empty when the configuration is not
    /// in resume mode.
    ///
    /// The spelling comes only from the recovery capability registry
    /// ([`resume_recipe`]); an agent without a native resume recipe there is
    /// refused rather than given a generic `--resume`.
    ///
    /// # Errors
    ///
    /// The agent has no recipe, the configuration names no native session id
    /// for it, or the id does not fit the recipe (a non-UUID for Claude Code,
    /// an option-like id the agent's parser cannot take).
    pub fn resume_args(&self) -> Result<Vec<String>, ResumeArgsError> {
        if !self.resume_mode {
            return Ok(Vec::new());
        }
        let agent = self.agent_type.display_name().to_string();
        let recipe = seeded_resume_recipe(&self.agent_type).map_err(|refusal| {
            ResumeArgsError::NoRecipe {
                agent: agent.clone(),
                refusal,
            }
        })?;
        let native_id =
            self.native_resume_id().ok_or_else(|| ResumeArgsError::MissingNativeId {
                agent: agent.clone(),
            })?;
        recipe
            .passthrough_args(&native_id)
            .map_err(|error| ResumeArgsError::Render { agent, error })
    }

    /// The native id the agent resumes: [`Self::resume_identifier`]. The test
    /// mock agent alone resumes by its session file's path.
    fn native_resume_id(&self) -> Option<String> {
        match self.agent_type {
            AgentType::MockAgent => self.resume_identifier.clone().or_else(|| {
                self.session_file_path.as_ref().map(|path| path.to_string_lossy().into_owned())
            }),
            _ => self.resume_identifier.clone(),
        }
    }
}

/// Why [`AgentLaunchConfig::resume_args`] cannot render a resume.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResumeArgsError {
    /// The agent has no native resume recipe in the recovery capability
    /// registry.
    #[error("{agent} has no native resume recipe: {refusal}")]
    NoRecipe {
        /// The agent's display name.
        agent: String,
        /// Why the registry refused it.
        refusal: String,
    },
    /// The agent resumes by native session id and the configuration names
    /// none.
    #[error("{agent} resumes by its native session id, and none was recorded for this launch")]
    MissingNativeId {
        /// The agent's display name.
        agent: String,
    },
    /// The recipe refused the id.
    #[error("the resume of {agent} cannot be rendered: {error}")]
    Render {
        /// The agent's display name.
        agent: String,
        /// The recipe's refusal.
        error: ah_recovery_capability::RenderError,
    },
}

/// [`resume_recipe`] when Agent Harbor also writes the session it resumes
/// (`ah_recovery_capability::Registry::seeded_resume`): the recipe a launch
/// configuration in resume mode, which always resumes a session Agent Harbor
/// wrote, renders. `agy`, Copilot, Cursor and Muse have a native resume and no
/// session writer, so a configuration forced into resume mode for them is
/// refused instead of pointed at a store nothing wrote.
pub fn seeded_resume_recipe(
    agent: &AgentType,
) -> Result<ah_recovery_capability::ResumeRecipe<'static>, String> {
    if *agent == AgentType::MockAgent {
        return Ok(ah_recovery_capability::test_only::mock_agent_resume());
    }
    match agent.software() {
        Some(software) => ah_recovery_capability::registry()
            .seeded_resume(software)
            .map_err(|refusal| refusal.to_string()),
        None => resume_recipe(agent),
    }
}

/// The native resume recipe of `agent` in the recovery capability registry
/// (`ah_recovery_capability`), or why it has none: the IDE chat stores and
/// unknown agents have no registry entry, and an entry may resume by protocol
/// only. The mock agent's recipe is the registry's test-only one.
pub fn resume_recipe(
    agent: &AgentType,
) -> Result<ah_recovery_capability::ResumeRecipe<'static>, String> {
    if *agent == AgentType::MockAgent {
        return Ok(ah_recovery_capability::test_only::mock_agent_resume());
    }
    let software = agent.software().ok_or_else(|| {
        format!(
            "no recovery capability is registered for {}",
            agent.display_name()
        )
    })?;
    ah_recovery_capability::registry()
        .native_resume(software)
        .map_err(|refusal| refusal.to_string())
}

/// Result of a session fork operation.
///
/// Contains the prepared workspace, generated session file path, launch configuration,
/// and metadata about the fork point.
///
/// # Lifecycle
///
/// After a successful fork:
/// 1. The `workspace` contains a writable copy of the filesystem at the snapshot point
/// 2. The `session_file_path` points to the generated session file within that workspace
/// 3. The `launch_config` can be used to spawn the agent process
///
/// When done, use `workspace.cleanup_token` with the snapshot provider to clean up resources.
#[derive(Debug)]
pub struct ForkedSession {
    /// The prepared workspace with filesystem restored to snapshot state.
    /// Use `workspace.exec_path` as the agent's working directory.
    pub workspace: PreparedWorkspace,

    /// Path to the generated session file within the workspace.
    /// This file contains the trimmed session with the injected message.
    pub session_file_path: PathBuf,

    /// Configuration for launching the agent.
    /// Contains all information needed to spawn the agent with the forked session.
    pub launch_config: AgentLaunchConfig,

    /// The event index this fork was created from.
    /// Events 0..fork_event_index are included in the session file.
    pub fork_event_index: usize,

    /// The content of the generated session file (for verification/debugging).
    /// Contains the trimmed session with injected message.
    pub session_content: SessionFileContent,

    /// The child's account affinity, when the fork was made with
    /// [`SessionForker::fork_session_with_affinity`]: the parent's account (when
    /// permitted) and its cumulative history exposure (`RAR-AREQ6`). The caller
    /// persists it on the child's session row and launches the child on
    /// `associated_account`.
    pub account_affinity: Option<SessionAccountAffinity>,

    /// How the agent's context is restored, from the agent's
    /// [`agent_restore_support`]. For [`RestoreMethod::Replay`] the session
    /// file is still written (Agent Harbor's readers find the history there),
    /// but `launch_config` is not in resume mode and carries the turns to
    /// replay instead.
    pub restore_method: RestoreMethod,

    /// The warning a replay fallback raises, for the caller to surface (it is
    /// also logged). `None` when the agent is resumed.
    pub restore_warning: Option<String>,
}

impl ForkedSession {
    /// Get the cleanup token for this fork's workspace.
    ///
    /// Use this token with the snapshot provider's `cleanup` method to release
    /// resources when the forked session is no longer needed.
    pub fn cleanup_token(&self) -> &str {
        &self.workspace.cleanup_token
    }
}

/// Errors that can occur during session forking.
///
/// This enum covers all failure modes in the forking workflow, from filesystem
/// operations to session file generation.
#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    /// The requested agent type has no registered session writer.
    #[error("Unsupported agent type: {0:?}")]
    UnsupportedAgent(AgentType),

    /// Error from the session writer during generation or injection.
    #[error("Session writer error: {0}")]
    SessionWriter(#[from] crate::Error),

    /// Error from the snapshot provider during branching or workspace creation.
    #[error("Snapshot provider error: {0}")]
    Snapshot(#[from] ah_fs_snapshots_traits::Error),

    /// I/O error during file operations.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// The requested event index exceeds the timeline length.
    #[error("Event index {requested} out of bounds (max: {max})")]
    EventIndexOutOfBounds {
        /// The requested event index.
        requested: usize,
        /// The maximum valid index (timeline length).
        max: usize,
    },

    /// The event timeline is empty.
    #[error("Cannot fork from empty timeline")]
    EmptyTimeline,

    /// Session file path computation failed.
    #[error("Failed to compute session path: {0}")]
    SessionPathComputation(String),

    /// The agent cannot be forked in place in its parent's working directory.
    ///
    /// Returned for agents whose native store is one database shared by every
    /// session (goose, opencode): writing a reconstructed store into the
    /// parent's own home would overwrite the parent's sessions.
    #[error("Agent {agent:?} cannot be forked in place: {reason}")]
    InPlaceUnsupported {
        /// The agent that was asked for.
        agent: AgentType,
        /// Why its native store rules an in-place fork out.
        reason: String,
    },

    /// An in-place fork was asked for with a relative directory.
    #[error("In-place fork paths must be absolute: {0}")]
    RelativeInPlacePath(PathBuf),

    /// The fork's repository LLM policy refuses it (`RAR-AREQ3`): its
    /// repositories are disjoint from the parent's governed repositories
    /// (`ContractError::DisjointRepositoryLlmPolicy`), or the account it asked
    /// for is not permitted. A transcript-carrying fork into an incompatible
    /// repository must start fresh instead.
    #[error("Fork refused by the repository LLM policy: {0}")]
    RepositoryLlmPolicy(#[from] ContractError),
}

/// What a fork's account affinity is resolved from (`RAR-AREQ6`;
/// `specs/Credentials-Management.md` § Durable Persistence and Lifecycle
/// Preservation, item 1).
#[derive(Clone, Debug, Default)]
pub struct ForkAccountAffinityRequest {
    /// The parent session's persisted affinity (`SessionRecord`'s
    /// `associated_account`, policy and `history_exposed_repositories`).
    pub parent: SessionAccountAffinity,
    /// The child's own repository view, when it has one that differs from the
    /// parent's (a seeded continuation into another workspace view, a fork
    /// that parks or adds repositories). `None` when the child runs over the
    /// parent's repositories (a timeline branch, an in-place reconstruction in
    /// the parent's working directory): the parent's persisted policy then
    /// governs it unchanged.
    pub child: Option<ForkChildPolicy>,
    /// Accounts that must not be inherited even when permitted — accounts in
    /// `AuthFailed`, or deleted from the registry.
    pub unavailable_accounts: Vec<String>,
    /// When the fork happens, Unix milliseconds (dates the child's lineage).
    pub at_ms: u64,
}

/// The child's own repository view for [`ForkAccountAffinityRequest::child`].
#[derive(Clone, Debug, Default)]
pub struct ForkChildPolicy {
    /// The child's workspace members, parked set, routing layers and
    /// configured accounts. Its `history_exposed` is extended with the
    /// parent's governed repositories by the resolution.
    pub inputs: RepoLlmPolicyInputs,
    /// The child contract's `repositories` grant, when it has one.
    pub grant: Option<Vec<String>>,
    /// The child launch's agent spelling (`claude`, `codex`), when it names
    /// one.
    pub agent: Option<String>,
}

/// Resolve a fork's account affinity: the child inherits the parent's
/// cumulative `history_exposed_repositories`
/// ($\text{GovernedRepos}(S_{\text{child}}) = \text{RemainingRepos}(S_{\text{child}})
/// \cup \text{GovernedRepos}(S_{\text{parent}})$) and the parent's
/// `associated_account` when that combined set permits it and it is
/// available, so the child's first turn hits the parent's warm prompt cache.
///
/// - Without a child view the child inherits the parent's affinity verbatim
///   (its governed repositories are the parent's).
/// - With one, the child's policy is resolved over its remaining repositories
///   plus the parent's history and additionally narrowed by the parent's
///   persisted allow-lists (which already encode every repository in the
///   parent's transcript, including ones the child's workspace no longer
///   lists). An empty result fails closed with
///   [`ContractError::DisjointRepositoryLlmPolicy`]; a permitted parent
///   account is bound as `fork_inherited`, otherwise the child's
///   highest-ranked permitted account is bound as its `initial` binding.
pub fn resolve_fork_account_affinity(
    request: &ForkAccountAffinityRequest,
) -> Result<SessionAccountAffinity, ForkError> {
    let parent = &request.parent;
    let available = |account: &str| !request.unavailable_accounts.iter().any(|a| a == account);
    let Some(child) = &request.child else {
        let mut inherited = parent.inherited_by_fork(request.at_ms);
        if inherited
            .associated_account
            .as_deref()
            .is_some_and(|account| !available(account))
        {
            // The parent's account cannot be used; the child keeps the policy
            // and history and its launch binds a permitted account.
            inherited.associated_account = None;
            inherited.associated_provider = None;
            inherited.account_lineage.clear();
        }
        return Ok(inherited);
    };

    // GovernedRepos(child) = RemainingRepos(child) ∪ GovernedRepos(parent).
    let mut inputs = child.inputs.clone();
    for repository in &parent.history_exposed_repositories {
        if !inputs.history_exposed.contains(repository) {
            inputs.history_exposed.push(repository.clone());
        }
    }
    // The inherited account is chosen below, never requested unconstrained.
    inputs.requested_account = None;
    let resolved =
        resolve_session_llm_policy(&inputs, child.grant.as_deref(), child.agent.as_deref())?;

    // The parent's persisted policy narrows the child as well.
    let permitted: Vec<&ah_credentials::routing::ConfiguredAccount> = resolved
        .policy
        .permitted_accounts
        .iter()
        .filter(|account| {
            parent.permits(&account.name, account.provider.as_ref().map(|p| p.id()))
                && child.agent.as_deref().is_none_or(|agent| account.agent == agent)
        })
        .collect();
    if permitted.is_empty() {
        return Err(ForkError::RepositoryLlmPolicy(
            ContractError::DisjointRepositoryLlmPolicy(DisjointRepoPolicyError {
                kind: DisjointRepoPolicyKind::NoPermittedAccount,
                repositories: resolved.policy.repositories.clone(),
            }),
        ));
    }

    let mut history = resolved.history_exposed_repositories.clone();
    for repository in &parent.history_exposed_repositories {
        if !history.contains(repository) {
            history.push(repository.clone());
        }
    }
    let providers = if resolved.policy.providers_restricted {
        let mut providers = resolved.policy.allowed_providers.clone();
        if let Some(parent_providers) = &parent.effective_allowed_providers {
            providers.retain(|p| parent_providers.iter().any(|q| q.eq_ignore_ascii_case(p)));
        }
        Some(providers)
    } else {
        parent.effective_allowed_providers.clone()
    };
    let accounts =
        if resolved.policy.restricts_accounts() || parent.effective_allowed_accounts.is_some() {
            let mut names: Vec<String> = Vec::new();
            for account in &permitted {
                if !names.contains(&account.name) {
                    names.push(account.name.clone());
                }
            }
            Some(names)
        } else {
            None
        };
    let mut affinity = SessionAccountAffinity {
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: providers,
        effective_allowed_accounts: accounts,
        history_exposed_repositories: history,
        // SDS7: the parent's data-source governing set travels with its
        // transcript; `parent.permits` above already filtered by it.
        governing_data_sources: parent.governing_data_sources.clone(),
        // The child inherits the parent's exposure set, not its workspace
        // facts: its own launch records those (Credentials-Management.md,
        // "What the record holds, and how it grows").
        workspace_facts: None,
    };

    let provider_of = |account: &ah_credentials::routing::ConfiguredAccount| {
        account.provider.as_ref().map(|p| p.id().to_string())
    };
    let inherited = parent
        .associated_account
        .as_deref()
        .and_then(|name| permitted.iter().find(|account| account.name == name && available(name)));
    match inherited {
        Some(account) => affinity.bind(
            account.name.clone(),
            provider_of(account).or_else(|| parent.associated_provider.clone()),
            AccountLineageReason::ForkInherited,
            request.at_ms,
        ),
        None => {
            // The parent's account is not permitted for the child (or is
            // unavailable): bind the child's highest-ranked permitted account.
            if let Some(account) = permitted.iter().find(|account| available(&account.name)) {
                affinity.bind(
                    account.name.clone(),
                    provider_of(account),
                    AccountLineageReason::Initial,
                    request.at_ms,
                );
            }
        }
    }
    Ok(affinity)
}

/// Where an in-place reconstructed fork runs: the parent's own working
/// directory and the home its agent keeps native sessions under.
///
/// Persistent-agent forks run "in the parent's working directory and
/// environment" (`specs/Persistent-Agents.md`, How a fork is made), because the
/// working directory is one of the agent's prompt-prefix inputs and a restored
/// snapshot elsewhere would put a different directory in the fork's first
/// request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InPlaceForkTarget {
    /// The parent's working directory; the fork is launched here unchanged.
    pub working_dir: PathBuf,
    /// The `HOME` the parent's agent runs with. The reconstructed native
    /// session file is written under it, beside the parent's own sessions.
    pub agent_home: PathBuf,
}

/// Why [`SessionForker::fork_session_in_place`] cannot fork `agent`, or
/// `None` when it can.
///
/// This is the single statement of which agents in-place reconstruction
/// covers, so that fork-mechanism selection
/// (`ah_agents::agent_fork::select_fork_mechanism`) never chooses
/// reconstruction for an agent the reconstruction then refuses.
pub fn in_place_fork_unsupported_reason(agent: &AgentType) -> Option<String> {
    // An agent the forker cannot restore by resuming is not reconstructed in
    // place either; the registry says which agents those are.
    if let AgentRestoreSupport::Stateless { reason } = agent_restore_support(agent) {
        return Some(reason);
    }
    // Of those that resume, which store layouts reconstruction covers.
    match agent {
        // One native file per session ID: a fresh ID never touches the
        // parent's history.
        AgentType::ClaudeCode | AgentType::Gemini | AgentType::Qwen => None,
        AgentType::Goose | AgentType::OpenCode => {
            Some("its native store is one database shared by every session".to_string())
        }
        // Codex keeps one rollout per thread, but it forks natively
        // (`codex exec fork`, the app-server's `thread/fork`), which
        // reproduces its own rollout exactly; a reconstructed rollout would
        // only approximate it, so none is written.
        AgentType::Codex => {
            Some("Codex forks natively, so its rollout is not reconstructed".to_string())
        }
        _ => Some("no resumable per-session native file layout is known for it".to_string()),
    }
}

/// How far an agent's own conversation state can be restored at a
/// `SessionMoment` (`specs/Agent-Time-Travel.md`, "Restarting the agent from a
/// SessionMoment", support levels `checkpoint | resume | stateless`).
///
/// No agent Agent Harbor integrates exposes first-class checkpoints, so the
/// catalog ([`agent_restore_support`]) declares only the two levels in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRestoreSupport {
    /// The agent resumes a prior session from artifacts the forker writes:
    /// the fork is launched in resume mode over the trimmed session.
    Resume,
    /// The agent cannot be resumed from anything the forker writes. A restore
    /// launches it fresh and replays the prompt turns instead, with a warning.
    Stateless {
        /// Why the agent cannot resume a fork.
        reason: String,
    },
}

/// The level at which [`SessionForker::fork_session_with_messages`] restores
/// `agent`'s state, read from the recovery capability registry
/// (`ah_recovery_capability::Registry::seeded_resume`): `Resume` exactly when
/// the agent has a native resume recipe **and** Agent Harbor writes the
/// session it resumes (a production session writer, §7.3 of
/// `specs/Agent-Session-Supervision.md`). Everything else (no recipe, no
/// writer, no registry entry at all) is `Stateless` with the registry's
/// reason, so an unknown agent is restored by prompt replay and never
/// launched with a guessed resume spelling. The mock agent resumes through
/// the registry's test-only recipe.
pub fn agent_restore_support(agent: &AgentType) -> AgentRestoreSupport {
    if *agent == AgentType::MockAgent {
        return AgentRestoreSupport::Resume;
    }
    let Some(software) = agent.software() else {
        return AgentRestoreSupport::Stateless {
            reason: format!(
                "no recovery capability is registered for {}, so Agent Harbor knows no native \
                 resume for it",
                agent.display_name()
            ),
        };
    };
    match ah_recovery_capability::registry().seeded_resume(software) {
        Ok(_) => AgentRestoreSupport::Resume,
        Err(refusal) => AgentRestoreSupport::Stateless {
            reason: refusal.to_string(),
        },
    }
}

/// How a restore reconstructed the agent's context: the `method` of the
/// restore provenance in `specs/Agent-Time-Travel.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreMethod {
    /// The agent is launched in resume mode over the trimmed session.
    Resume,
    /// The agent is launched fresh and the prompt turns are replayed
    /// (`contextReconstruction: "replay"`), which reconstructs the context
    /// only approximately.
    Replay,
}

impl RestoreMethod {
    /// The provenance name: `resume` or `replay`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resume => "resume",
            Self::Replay => "replay",
        }
    }
}

/// The prompt turns a replay restore feeds a fresh agent: the user turns of
/// events `0..up_to_event_index`, then the queued turns injected at the fork
/// point, in order.
pub fn replay_turns(
    timeline: &ObservedEventTimeline,
    up_to_event_index: usize,
    injected_messages: &[String],
) -> Vec<String> {
    timeline
        .events
        .iter()
        .take(up_to_event_index)
        .filter_map(|event| match &event.kind {
            ObservedEventKind::UserMessage { content } => Some(content.clone()),
            _ => None,
        })
        .chain(injected_messages.iter().cloned())
        .collect()
}

/// The result of [`SessionForker::fork_session_in_place`].
///
/// Nothing is restored and no workspace is created, so there is no cleanup
/// token: the only artefact is the session file, which belongs to the fork.
#[derive(Debug)]
pub struct ReconstructedFork {
    /// The fresh agent-native session ID the reconstructed file carries; the
    /// agent resumes the fork by this ID.
    pub fork_session_id: String,
    /// The written session file.
    pub session_file_path: PathBuf,
    /// The parent's working directory, which the fork runs in.
    pub working_dir: PathBuf,
    /// Launch description for the forked agent, resuming by
    /// [`Self::fork_session_id`] in [`Self::working_dir`].
    pub launch_config: AgentLaunchConfig,
    /// Events `0..fork_event_index` of the parent's timeline are in the file.
    pub fork_event_index: usize,
    /// The bytes written, for verification.
    pub session_content: SessionFileContent,
    /// The fork's account affinity, when made with
    /// [`SessionForker::fork_session_in_place_with_affinity`] (`RAR-AREQ6`).
    pub account_affinity: Option<SessionAccountAffinity>,
}

/// Orchestrates the session forking workflow.
///
/// The `SessionForker` coordinates between snapshot providers and session writers
/// to create forked sessions. It maintains a registry of session writers for different
/// agent types and handles the complete forking workflow.
///
/// # Thread Safety
///
/// `SessionForker` is `Send + Sync` and can be safely shared across threads.
/// The internal session writer registry uses `Arc<dyn AgentSessionWriter>` for
/// thread-safe sharing.
///
/// # Example
///
/// ```rust,ignore
/// use ah_core::{SessionForker, AgentType};
/// use std::sync::Arc;
///
/// let provider: Arc<dyn FsSnapshotProvider> = // create provider
/// let mut forker = SessionForker::new(provider);
///
/// // Register writers for each supported agent type
/// forker.register_writer(AgentType::ClaudeCode, Arc::new(ClaudeCodeSessionWriter::for_forks()));
///
/// // Fork a session
/// let forked = forker.fork_session(&snapshot, &timeline, 5, "Continue here", AgentType::ClaudeCode).await?;
/// ```
pub struct SessionForker {
    /// Snapshot provider for filesystem operations.
    snapshot_provider: Arc<dyn FsSnapshotProvider>,

    /// Optional durable allocator used by production write-ahead substrates.
    workspace_brancher: Option<SessionWorkspaceBrancher>,

    /// Session writers for each agent type.
    /// Writers are registered via `register_writer` and looked up by agent type during forking.
    session_writers: HashMap<AgentType, Arc<dyn AgentSessionWriter>>,
}

impl SessionForker {
    /// Create a new session forker with the given snapshot provider.
    ///
    /// # Arguments
    ///
    /// * `snapshot_provider` - The snapshot provider to use for filesystem operations
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use ah_core::SessionForker;
    /// use std::sync::Arc;
    ///
    /// let provider: Arc<dyn FsSnapshotProvider> = // create provider
    /// let forker = SessionForker::new(provider);
    /// ```
    pub fn new(snapshot_provider: Arc<dyn FsSnapshotProvider>) -> Self {
        Self {
            snapshot_provider,
            workspace_brancher: None,
            session_writers: HashMap::new(),
        }
    }

    /// Override workspace restoration with a durable async allocator.
    pub fn with_workspace_brancher(mut self, brancher: SessionWorkspaceBrancher) -> Self {
        self.workspace_brancher = Some(brancher);
        self
    }

    /// Register a session writer for an agent type.
    ///
    /// Each agent type can have at most one registered writer. Registering a new
    /// writer for an existing agent type will replace the previous one.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The agent type this writer handles
    /// * `writer` - The session writer implementation
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use ah_core::{SessionForker, AgentType};
    /// use std::sync::Arc;
    ///
    /// let mut forker = SessionForker::new(provider);
    /// forker.register_writer(AgentType::ClaudeCode, Arc::new(ClaudeCodeSessionWriter::for_forks()));
    /// ```
    pub fn register_writer(&mut self, agent_type: AgentType, writer: Arc<dyn AgentSessionWriter>) {
        self.session_writers.insert(agent_type, writer);
    }

    /// Check if a session writer is registered for the given agent type.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The agent type to check
    ///
    /// # Returns
    ///
    /// `true` if a writer is registered for this agent type, `false` otherwise.
    pub fn has_writer(&self, agent_type: &AgentType) -> bool {
        self.session_writers.contains_key(agent_type)
    }

    /// Get the registered session writer for an agent type.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The agent type to look up
    ///
    /// # Returns
    ///
    /// Reference to the session writer if registered, `None` otherwise.
    pub fn get_writer(&self, agent_type: &AgentType) -> Option<&Arc<dyn AgentSessionWriter>> {
        self.session_writers.get(agent_type)
    }

    /// Get the list of registered agent types.
    ///
    /// # Returns
    ///
    /// Iterator over agent types that have registered session writers.
    pub fn registered_agent_types(&self) -> impl Iterator<Item = &AgentType> {
        self.session_writers.keys()
    }

    /// Fork a session from a specific snapshot.
    ///
    /// This method performs the complete forking workflow:
    /// 1. Creates a writable workspace by branching from the snapshot
    /// 2. Generates a session file trimmed to the fork point
    /// 3. Injects the user's continuation message
    /// 4. Writes the session file to the workspace
    /// 5. Prepares the launch configuration
    /// 6. Checks the agent's [`agent_restore_support`]: an agent that cannot
    ///    resume the fork is launched fresh, with the prompt turns to replay
    ///    and a warning ([`ForkedSession::restore_method`])
    ///
    /// # Arguments
    ///
    /// * `snapshot_ref` - Reference to the snapshot to fork from
    /// * `event_timeline` - The observed event timeline for the session
    /// * `up_to_event_index` - Fork at this event index (events 0..up_to_event_index are included)
    /// * `injected_message` - User message to inject at the fork point
    /// * `agent_type` - The agent type to generate the session for
    ///
    /// # Returns
    ///
    /// A [`ForkedSession`] containing the workspace, session file, and launch configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ForkError`] if:
    /// - The agent type has no registered session writer
    /// - The event index is out of bounds
    /// - Snapshot branching fails
    /// - Session file generation fails
    /// - File I/O operations fail
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let forked = forker.fork_session(
    ///     &snapshot_ref,
    ///     &timeline,
    ///     5,
    ///     "Please try a different approach.",
    ///     AgentType::ClaudeCode,
    /// ).await?;
    ///
    /// println!("Forked at event {}", forked.fork_event_index);
    /// println!("Workspace: {:?}", forked.workspace.exec_path);
    /// ```
    pub async fn fork_session(
        &self,
        snapshot_ref: &SnapshotRef,
        event_timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        injected_message: &str,
        agent_type: AgentType,
    ) -> Result<ForkedSession, ForkError> {
        self.fork_session_with_messages(
            snapshot_ref,
            event_timeline,
            up_to_event_index,
            &[injected_message.to_string()],
            agent_type,
        )
        .await
    }

    /// Fork a session and deliver each queued user turn as a distinct turn,
    /// preserving durable inbox order.
    ///
    /// Unlike joining queued inputs into one string, this retains turn
    /// boundaries in every [`AgentSessionWriter`] implementation. An empty
    /// slice performs a history-only continuation without inventing a blank
    /// user turn.
    ///
    /// For an agent that is resumed ([`RestoreMethod::Resume`]) every turn but
    /// the last is injected into the session file, and the last is the
    /// launch's [`AgentLaunchConfig::pending_turn`], the prompt the resumed
    /// agent is launched with: a resumed agent never acts on a trailing user
    /// turn in its session, and a turn both in the file and in the prompt
    /// would be taken twice. For an agent restored by prompt replay every turn
    /// is injected (the file is for Agent Harbor's readers) and replayed.
    pub async fn fork_session_with_messages(
        &self,
        snapshot_ref: &SnapshotRef,
        event_timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        injected_messages: &[String],
        agent_type: AgentType,
    ) -> Result<ForkedSession, ForkError> {
        // Validate input
        self.validate_fork_request(event_timeline, up_to_event_index, &agent_type)?;

        // 1. Branch from snapshot to create writable workspace
        let workspace = match &self.workspace_brancher {
            Some(brancher) => brancher(snapshot_ref.clone(), WorkingCopyMode::CowOverlay).await?,
            None if self.snapshot_provider.kind() == SnapshotProviderKind::Zfs => {
                return Err(ah_fs_snapshots_traits::Error::provider(
                    "ZFS session forks require a durable workspace brancher",
                )
                .into());
            }
            None => self
                .snapshot_provider
                .branch_from_snapshot(snapshot_ref, WorkingCopyMode::CowOverlay)?,
        };

        // 2. Get session writer for this agent type
        let writer = self
            .session_writers
            .get(&agent_type)
            .ok_or_else(|| ForkError::UnsupportedAgent(agent_type.clone()))?;

        // 3. Generate session file trimmed to fork point.
        //
        // A resumed fork is a new session of the agent, recorded in the
        // branched workspace (`fork_session_metadata`): the launcher carries
        // it into the agent's own home, which may be shared with the parent
        // (the AH-managed agent home, or the caller's), where the parent's ID
        // names the parent's session.
        let fork_metadata =
            fork_session_metadata(&agent_type, &event_timeline.session, &workspace.exec_path);
        let session_metadata = fork_metadata.as_ref().unwrap_or(&event_timeline.session);
        let mut session_content =
            writer.generate_session_file(event_timeline, up_to_event_index, session_metadata)?;

        // 4. Inject the queued user turns separately and in durable order. A
        //    resumed agent takes the last one as its launch prompt instead
        //    (`AgentLaunchConfig::pending_turn`), so it is left out of the file.
        //    Each injected turn names the fork, the ID it is stored under and
        //    the workspace it runs in, even when no entry before the fork
        //    point names them.
        let restore_support = agent_restore_support(&agent_type);
        let (file_turns, pending_turn) = split_queued_turns(&restore_support, injected_messages);
        let grok_session_id = (agent_type == AgentType::Grok).then(generate_grok_fork_session_id);
        let stored_session_id = grok_session_id
            .clone()
            .or_else(|| session_content.native_session_id.clone())
            .unwrap_or_else(|| session_metadata.session_id.clone());
        for message in file_turns {
            writer.inject_message_for(
                &mut session_content,
                message,
                SessionFileIdentity::new(&stored_session_id, &workspace.exec_path),
            )?;
        }

        // 5. Write session file to workspace
        // Codex finds the rollout by the thread UUID the writer stored.
        let fork_session_id = match agent_type {
            AgentType::Grok => grok_session_id.as_deref(),
            AgentType::Codex => session_content.native_session_id.as_deref(),
            AgentType::ClaudeCode | AgentType::Qwen | AgentType::AntiGravity => {
                Some(session_metadata.session_id.as_str())
            }
            _ => None,
        };
        let session_file_path = self.compute_session_path_for_metadata(
            &workspace,
            &agent_type,
            session_metadata,
            fork_session_id,
        )?;

        if fork_file_is_named_by_its_id(&agent_type) {
            write_new_session_file(&session_file_path, &session_content.bytes)?;
        } else {
            // A store with a fixed name, which the workspace already holds
            // when it was branched from an earlier fork's: the fork replaces
            // that copy (`fork_file_is_named_by_its_id`).
            if let Some(parent) = session_file_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&session_file_path, &session_content.bytes)?;
        }

        // 6. Prepare launch configuration
        if let Some(fork_session_id) = grok_session_id.as_deref() {
            self.write_grok_companion_files(
                &workspace,
                &session_file_path,
                fork_session_id,
                session_metadata,
                &session_content,
            )?;
        }

        let resume_identifier = if let Some(fork_session_id) = grok_session_id {
            Some(fork_session_id)
        } else if matches!(
            agent_type,
            AgentType::ClaudeCode | AgentType::Gemini | AgentType::Qwen
        ) {
            // They resume by the session ID the fork was written under.
            Some(session_metadata.session_id.clone())
        } else {
            // The writer chose the ID the session is stored under (opencode
            // mints a fresh `ses_…` ID when the recorded one does not fit,
            // Codex a fresh thread UUID).
            session_content.native_session_id.clone()
        };
        let mut launch_config = AgentLaunchConfig::for_resumed_fork(
            agent_type,
            workspace.exec_path.clone(),
            session_file_path.clone(),
            resume_identifier,
        );
        launch_config.pending_turn = pending_turn;
        // A fork before the first event with no earlier queued turn leaves a
        // session with no conversation in it, which the agent cannot resume
        // (`claude --resume <id>` of an empty transcript exits with "No
        // conversation found"). There is no history to continue, so the agent
        // is launched fresh, with the pending turn as its prompt.
        if restore_support == AgentRestoreSupport::Resume
            && up_to_event_index == 0
            && file_turns.is_empty()
        {
            launch_config.resume_mode = false;
        }

        // 7. Validate the agent's restore support level and fall back to
        //    prompt replay, with a warning, when it cannot be resumed.
        let (restore_method, restore_warning) = match restore_support {
            AgentRestoreSupport::Resume => (RestoreMethod::Resume, None),
            AgentRestoreSupport::Stateless { reason } => {
                let agent = launch_config.agent_type.display_name();
                let warning = format!(
                    "{agent} cannot resume a restored session ({reason}); falling back to prompt \
                     replay, which reconstructs the conversation context only approximately"
                );
                tracing::warn!(agent = %agent, "{warning}");
                launch_config.resume_mode = false;
                launch_config.replay_turns =
                    replay_turns(event_timeline, up_to_event_index, injected_messages);
                (RestoreMethod::Replay, Some(warning))
            }
        };

        Ok(ForkedSession {
            workspace,
            session_file_path,
            launch_config,
            fork_event_index: up_to_event_index,
            session_content,
            account_affinity: None,
            restore_method,
            restore_warning,
        })
    }

    /// [`Self::fork_session_with_messages`] for a child that carries its
    /// parent's transcript, preserving the parent's account and cumulative
    /// history taint (`RAR-AREQ6`, `RAR-AREQ3`).
    ///
    /// The child's affinity is resolved **before** any workspace is branched
    /// or any session file written ([`resolve_fork_account_affinity`]): a fork
    /// whose repositories are disjoint from the parent's governed repositories
    /// fails closed with [`ForkError::RepositoryLlmPolicy`] and leaves nothing
    /// behind, so the parent's transcript never reaches an account forbidden
    /// from seeing it.
    pub async fn fork_session_with_affinity(
        &self,
        snapshot_ref: &SnapshotRef,
        event_timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        injected_messages: &[String],
        agent_type: AgentType,
        affinity: &ForkAccountAffinityRequest,
    ) -> Result<ForkedSession, ForkError> {
        let account_affinity = resolve_fork_account_affinity(affinity)?;
        let mut forked = self
            .fork_session_with_messages(
                snapshot_ref,
                event_timeline,
                up_to_event_index,
                injected_messages,
                agent_type,
            )
            .await?;
        forked.account_affinity = Some(account_affinity);
        Ok(forked)
    }

    /// [`Self::fork_session_in_place`] preserving the parent's account and
    /// cumulative history taint — the reconstruction behind `--btw` and
    /// fork-mode prompts (`RAR-AREQ6`). As with
    /// [`Self::fork_session_with_affinity`], the affinity is resolved before
    /// the session file is written, so a disjoint fork writes nothing.
    pub fn fork_session_in_place_with_affinity(
        &self,
        event_timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        injected_messages: &[String],
        agent_type: AgentType,
        target: &InPlaceForkTarget,
        affinity: &ForkAccountAffinityRequest,
    ) -> Result<ReconstructedFork, ForkError> {
        let account_affinity = resolve_fork_account_affinity(affinity)?;
        let mut fork = self.fork_session_in_place(
            event_timeline,
            up_to_event_index,
            injected_messages,
            agent_type,
            target,
        )?;
        fork.account_affinity = Some(account_affinity);
        Ok(fork)
    }

    /// Reconstruct a fork **without restoring a snapshot**, so the fork runs
    /// in the parent's own working directory.
    ///
    /// This is the session-file reconstruction mechanism of
    /// `specs/Persistent-Agents.md` (How a fork is made, item 2): the native
    /// session file is regenerated from the observed timeline up to
    /// `up_to_event_index`, each injected message but the last is appended as
    /// its own user turn, and the file is written under `target.agent_home`
    /// with a **fresh session ID**, so the parent's own session is never
    /// touched. The snapshot provider is not consulted.
    ///
    /// The last injected message is the launch's
    /// [`AgentLaunchConfig::pending_turn`], as in
    /// [`Self::fork_session_with_messages`]: a resumed agent does not act on a
    /// trailing user turn in its session (`specs/Agent-Time-Travel.md`,
    /// "Restarting the agent from a SessionMoment").
    ///
    /// Only agents whose native store is one file per session ID are
    /// supported (Claude Code, Gemini CLI, Qwen Code). Agents that keep every
    /// session in one database (goose, opencode) return
    /// [`ForkError::InPlaceUnsupported`] rather than overwrite the parent's
    /// store, and so does Codex, which forks natively
    /// ([`in_place_fork_unsupported_reason`]).
    pub fn fork_session_in_place(
        &self,
        event_timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        injected_messages: &[String],
        agent_type: AgentType,
        target: &InPlaceForkTarget,
    ) -> Result<ReconstructedFork, ForkError> {
        if let Some(reason) = in_place_fork_unsupported_reason(&agent_type) {
            return Err(ForkError::InPlaceUnsupported {
                agent: agent_type,
                reason,
            });
        }
        self.validate_fork_request(event_timeline, up_to_event_index, &agent_type)?;
        for path in [&target.working_dir, &target.agent_home] {
            if !path.is_absolute() {
                return Err(ForkError::RelativeInPlacePath(path.clone()));
            }
        }

        // The fork is a new session of the agent: a new ID, in the parent's
        // directory. Everything else (model, branch, version) is the
        // parent's, which is what keeps the regenerated prefix comparable.
        let fork_session_id = Uuid::new_v4().to_string();
        let mut metadata = event_timeline.session.clone();
        metadata.session_id = fork_session_id.clone();
        metadata.cwd = target.working_dir.clone();

        let session_file_path = match &agent_type {
            AgentType::ClaudeCode => crate::agent_paths::claude_project_session_path(
                &target.agent_home,
                &target.working_dir,
                &fork_session_id,
            ),
            AgentType::Gemini => prepare_gemini_session_path(
                &target.agent_home,
                &target.working_dir,
                &fork_session_id,
                metadata.started_at,
            )?,
            AgentType::Qwen => target
                .agent_home
                .join(".qwen")
                .join("projects")
                .join(crate::agent_paths::qwen_project_dir_name(
                    &target.working_dir,
                ))
                .join("chats")
                .join(format!("{fork_session_id}.jsonl")),
            // Refused above by `in_place_fork_unsupported_reason`; kept as a
            // refusal rather than a panic should the two ever disagree.
            other => {
                return Err(ForkError::InPlaceUnsupported {
                    agent: other.clone(),
                    reason: "no resumable per-session native file layout is known for it"
                        .to_string(),
                });
            }
        };

        let writer = self
            .session_writers
            .get(&agent_type)
            .ok_or_else(|| ForkError::UnsupportedAgent(agent_type.clone()))?;
        let mut session_content =
            writer.generate_session_file(event_timeline, up_to_event_index, &metadata)?;
        // As in a fork from a snapshot: every queued turn but the last is
        // injected, naming the fork, and the last is the prompt the resumed
        // fork is launched with. Only agents that resume are forked in place
        // (`in_place_fork_unsupported_reason`).
        let (file_turns, pending_turn) =
            split_queued_turns(&AgentRestoreSupport::Resume, injected_messages);
        for message in file_turns {
            writer.inject_message_for(
                &mut session_content,
                message,
                SessionFileIdentity::new(&fork_session_id, &target.working_dir),
            )?;
        }

        // A fresh UUID never collides, and if it somehow did, failing is
        // better than overwriting another session's history.
        write_new_session_file(&session_file_path, &session_content.bytes)?;

        let mut launch_config = AgentLaunchConfig::new_for_fork(
            agent_type,
            target.working_dir.clone(),
            session_file_path.clone(),
        )
        .with_resume_identifier(fork_session_id.clone());
        launch_config.pending_turn = pending_turn;
        // A fork before the first event with no earlier queued turn has no
        // conversation to resume, so it is launched fresh with its prompt, as
        // in `fork_session_with_messages`.
        if up_to_event_index == 0 && file_turns.is_empty() {
            launch_config.resume_mode = false;
        }

        Ok(ReconstructedFork {
            account_affinity: None,
            fork_session_id,
            session_file_path,
            working_dir: target.working_dir.clone(),
            launch_config,
            fork_event_index: up_to_event_index,
            session_content,
        })
    }

    /// Validate the fork request parameters.
    ///
    /// # Arguments
    ///
    /// * `timeline` - The event timeline
    /// * `up_to_event_index` - The requested fork point
    /// * `agent_type` - The agent type to fork for
    ///
    /// # Returns
    ///
    /// `Ok(())` if validation passes, `Err(ForkError)` otherwise.
    fn validate_fork_request(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        agent_type: &AgentType,
    ) -> Result<(), ForkError> {
        // Check that we have a writer for this agent type
        if !self.session_writers.contains_key(agent_type) {
            return Err(ForkError::UnsupportedAgent(agent_type.clone()));
        }

        // Check that the event index is valid
        if up_to_event_index > timeline.len() {
            return Err(ForkError::EventIndexOutOfBounds {
                requested: up_to_event_index,
                max: timeline.len(),
            });
        }

        Ok(())
    }

    /// Compute the session file path for an agent type within the workspace.
    ///
    /// Each agent type has its own convention for session file storage. This method
    /// returns the appropriate path within the workspace for the given agent type.
    ///
    /// # Arguments
    ///
    /// * `workspace` - The prepared workspace
    /// * `agent_type` - The agent type
    ///
    /// # Returns
    ///
    /// The path where the session file should be written.
    ///
    /// # Session Path Conventions
    ///
    /// - **Claude Code**: `.claude/projects/<slug of the workspace>/<session-id>.jsonl`
    /// - **Codex**: `.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<thread-uuid>.jsonl`
    ///   (see [`crate::agent_paths::codex_rollout_relative_path`])
    /// - **Goose**: `<goose data dir>/sessions/sessions.db` (SQLite; platform-specific,
    ///   see [`crate::agent_paths::goose_sessions_db_path`])
    /// - **OpenCode**: `.local/share/opencode/opencode.db` (SQLite)
    /// - **Grok**: `.grok/sessions/<url-encoded-cwd>/<session-uuid>/chat_history.jsonl`
    /// - **MockAgent**: `.mock-agent/sessions/forked.jsonl`
    #[cfg(test)]
    fn compute_session_path(
        &self,
        workspace: &PreparedWorkspace,
        agent_type: &AgentType,
    ) -> Result<PathBuf, ForkError> {
        let metadata = crate::observed_events::SessionMetadata::new(
            "forked".to_string(),
            workspace.exec_path.clone(),
        );
        self.compute_session_path_for_metadata(workspace, agent_type, &metadata, Some("forked"))
    }

    fn compute_session_path_for_metadata(
        &self,
        workspace: &PreparedWorkspace,
        agent_type: &AgentType,
        session_metadata: &crate::observed_events::SessionMetadata,
        fork_session_id: Option<&str>,
    ) -> Result<PathBuf, ForkError> {
        let base = &workspace.exec_path;

        let path = match agent_type {
            AgentType::ClaudeCode => {
                // Claude Code stores a session at
                // `~/.claude/projects/<slug of its cwd>/<session-id>.jsonl` and
                // resumes it by that ID: the workspace-relative spelling of
                // that layout, for the workspace as cwd. The launcher carries
                // it into the Claude home the agent runs with.
                let session_id = fork_session_id.unwrap_or(session_metadata.session_id.as_str());
                let project = dunce::canonicalize(base).unwrap_or_else(|_| base.clone());
                crate::agent_paths::claude_project_session_path(base, &project, session_id)
            }
            AgentType::Codex => {
                // `codex resume <uuid>` finds the thread among the rollouts
                // under `$CODEX_HOME/sessions` by the UUID in the file name,
                // which must be the one in the `session_meta` header. The
                // workspace's `.codex` is the CODEX_HOME layout the launcher
                // carries the rollout from.
                let thread_id = fork_session_id.unwrap_or(session_metadata.session_id.as_str());
                base.join(".codex").join(crate::agent_paths::codex_rollout_relative_path(
                    thread_id,
                    session_metadata.started_at,
                ))
            }
            AgentType::Goose => {
                // Current Goose (1.2x+) persists every session into a single
                // SQLite database under its platform data dir and resumes only
                // from it (the reverse-engineered per-session `*.jsonl` layout is
                // a legacy importer goose will not resume). The store's directory
                // is platform-specific — `<XDG_DATA_HOME>/goose/sessions` on unix,
                // `%APPDATA%\Block\goose\data\sessions` on Windows — and the
                // filename MUST be exactly `sessions.db` for goose to find it.
                //
                // The fork is written in the workspace's spelling of a home, so the shared
                // home-relative derivation in `crate::agent_paths` (which the
                // launcher, the recorder watch roots and
                // `ah_agents::goose::GooseSessionWriter::storage_pattern` all use)
                // applies verbatim. Only the `sessions.db` stem is mirrored from
                // the writer, because the `AgentSessionWriter` trait does not
                // expose it.
                crate::agent_paths::goose_sessions_db_path(base)
            }
            AgentType::OpenCode => {
                // Every in-window opencode release (1.14.x .. 1.17.x) persists
                // sessions into a single SQLite database at
                // `<XDG_DATA_HOME>/opencode/opencode.db` and resumes only from it
                // (the pre-1.2 multi-file JSON layout is migrated into this db on
                // first launch). The filename MUST be exactly `opencode.db`.
                //
                // Keep in sync with `ah_agents::opencode_session::OpenCodeSessionWriter`:
                // `file_extension()` == "db" and `storage_pattern()` == OpenCode's
                // data dir. The fork is written in the workspace's spelling of a
                // home, at the home-relative default of `crate::agent_paths`
                // (OpenCode's data dir when `XDG_DATA_HOME` is unset, on every
                // platform); the launcher then hands it to `opencode import`
                // (`ah_agents::resumed_session`), which takes it into the store
                // of the home the agent runs with. See the Goose note above for
                // why the stem is mirrored rather than derived from the writer
                // trait.
                base.join(crate::agent_paths::opencode_data_dir_relative()).join("opencode.db")
            }
            AgentType::Grok => {
                let session_id = fork_session_id.unwrap_or(session_metadata.session_id.as_str());
                grok_session_dir_for_workspace(workspace, session_id).join(GROK_CHAT_HISTORY_FILE)
            }
            AgentType::Gemini => {
                // Gemini resolves `--resume <session-id>` through its native
                // per-project registry. The fork is written with `base` as
                // both home and cwd; the launcher registers it again in the
                // Gemini home the agent runs with.
                prepare_gemini_session_path(
                    base,
                    base,
                    &session_metadata.session_id,
                    session_metadata.started_at,
                )?
            }
            AgentType::Qwen => {
                // Qwen Code (a Gemini CLI fork) diverged from gemini's on-disk
                // scheme: it persists a claude-code-style parentUuid JSONL at
                // `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl` and
                // resumes BY SESSION ID via `-r <id>` (see the launch-arg match
                // above). `sanitize(cwd)` replaces every non-alphanumeric char
                // with `-` (qwen's `sanitizeCwd`, identical to claude-code's
                // `encode_project_path`). The filename stem MUST equal the
                // session id so `-r <id>` finds the file when the chats dir is
                // scanned. Keep in sync with
                // `ah_agents::qwen_session::QwenSessionWriter`
                // (`file_extension()` == "jsonl").
                let session_id = fork_session_id.unwrap_or(session_metadata.session_id.as_str());
                let encoded: String = base
                    .to_string_lossy()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect();
                base.join(".qwen")
                    .join("projects")
                    .join(encoded)
                    .join("chats")
                    .join(format!("{session_id}.jsonl"))
            }
            AgentType::Copilot => {
                return Err(ForkError::UnsupportedAgent(AgentType::Copilot));
            }
            AgentType::Cursor => {
                return Err(ForkError::UnsupportedAgent(AgentType::Cursor));
            }
            AgentType::Muse => {
                // No Muse session writer until the Muse campaign's M5/M7.
                return Err(ForkError::UnsupportedAgent(AgentType::Muse));
            }
            AgentType::Zcode => {
                // No ZCode session writer until the ZCode campaign's M10.
                return Err(ForkError::UnsupportedAgent(AgentType::Zcode));
            }
            AgentType::MinimaxCode => {
                // No MiniMax Code session writer until its campaign's M10.
                return Err(ForkError::UnsupportedAgent(AgentType::MinimaxCode));
            }
            AgentType::CopilotChat | AgentType::Windsurf | AgentType::Zed => {
                return Err(ForkError::UnsupportedAgent(agent_type.clone()));
            }
            AgentType::AntiGravity => {
                // A fork materializes in agy's transcript layout,
                // brain/<id>/.system_generated/logs/, so AH readers find it
                // by conversation id. The writer emits every field in full
                // (no `truncated_fields`), so the fork is named after the
                // complete transcript, `transcript_full.jsonl`: naming it after
                // the lossy `transcript.jsonl` would make every AH reader
                // report the fork as a lossy fallback and `--require-full`
                // refuse it. The name does not affect `agy` itself: it resumes
                // by conversation ID (`--conversation <ID>`) from its
                // authoritative `conversations/<id>.db` store, and writes both
                // transcripts only as mirrors (see
                // docs/research/AntiGravity-Session-File-Format.md, "Forks").
                let conversation_id =
                    fork_session_id.unwrap_or(session_metadata.session_id.as_str());
                base.join(".gemini")
                    .join("antigravity-cli")
                    .join("brain")
                    .join(conversation_id)
                    .join(".system_generated")
                    .join("logs")
                    .join(ANTIGRAVITY_FORK_TRANSCRIPT_FILE_NAME)
            }
            AgentType::MockAgent => {
                // Mock agent for testing
                base.join(".mock-agent").join("sessions").join("forked.jsonl")
            }
            AgentType::Unknown(name) => {
                // Generic path for unknown agents
                base.join(format!(".{}", name)).join("sessions").join("forked.jsonl")
            }
        };

        Ok(path)
    }

    fn write_grok_companion_files(
        &self,
        workspace: &PreparedWorkspace,
        session_file_path: &std::path::Path,
        fork_session_id: &str,
        session_metadata: &crate::observed_events::SessionMetadata,
        session_content: &SessionFileContent,
    ) -> Result<(), ForkError> {
        let session_dir = session_file_path.parent().ok_or_else(|| {
            ForkError::SessionPathComputation(format!(
                "Grok chat history path has no parent: {}",
                session_file_path.display()
            ))
        })?;
        std::fs::create_dir_all(session_dir)?;

        let now = Utc::now().to_rfc3339();
        let message_count = session_content
            .bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .count();
        let cwd = workspace.exec_path.to_string_lossy().to_string();
        let summary = json!({
            "info": {
                "id": fork_session_id,
                "cwd": cwd,
            },
            "session_summary": format!(
                "Agent Harbor fork of session {}",
                session_metadata.session_id
            ),
            "created_at": now,
            "updated_at": now,
            "num_messages": message_count,
            "num_chat_messages": message_count.saturating_sub(1),
            "current_model_id": session_metadata
                .model
                .clone()
                .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("xai")),
            "chat_format_version": 1,
            "forked_from": {
                "session_id": session_metadata.session_id,
                "cwd": session_metadata.cwd.to_string_lossy(),
            },
        });

        let summary_bytes = serde_json::to_vec_pretty(&summary).map_err(|err| {
            ForkError::SessionPathComputation(format!(
                "failed to serialize Grok summary.json: {err}"
            ))
        })?;
        std::fs::write(session_dir.join("summary.json"), summary_bytes)?;
        std::fs::write(session_dir.join("updates.jsonl"), [])?;
        std::fs::write(session_dir.join("rewind_points.jsonl"), [])?;
        Ok(())
    }
}

/// The metadata a resumed fork for `agent_type` is written with, or `None`
/// to write it with the recorded session's own.
///
/// The fork runs in the branched workspace, and its session must record that
/// directory: an interactive `codex resume` of a thread recorded elsewhere
/// stops to ask which directory to use, and Claude Code and Qwen Code find a
/// session under the slug of the directory they run in.
///
/// A fork is a new session, so it gets a fresh native ID in the agent's own
/// format even when the recorded session has one: the launcher carries the
/// session into the agent's home, which may hold the parent's own session
/// under the parent's ID (the AH-managed agent home is shared by every
/// session of the agent; `--home-isolation host` is the caller's own). Grok
/// mints its ID separately ([`generate_grok_fork_session_id`]), and opencode's
/// writer mints a `ses_…` ID for a blank one.
///
/// AntiGravity is restored by replay, but its fork is still a new
/// conversation: the transcript is filed under
/// `brain/<conversation id>/`, which under the parent's ID is the parent's
/// own (agy's conversation IDs are v4 UUIDs,
/// `docs/research/AntiGravity-Session-File-Format.md`, "On-disk layout").
fn fork_session_metadata(
    agent_type: &AgentType,
    recorded: &crate::observed_events::SessionMetadata,
    workspace: &Path,
) -> Option<crate::observed_events::SessionMetadata> {
    let session_id = match agent_type {
        AgentType::Codex => Uuid::now_v7().hyphenated().to_string(),
        AgentType::ClaudeCode | AgentType::Gemini | AgentType::Qwen | AgentType::AntiGravity => {
            Uuid::new_v4().hyphenated().to_string()
        }
        AgentType::OpenCode => String::new(),
        AgentType::Goose => goose_fork_session_id(Utc::now()),
        _ => return None,
    };
    let mut metadata = recorded.clone();
    metadata.cwd = workspace.to_path_buf();
    metadata.session_id = session_id;
    Some(metadata)
}

/// The queued user turns a fork writes into its session file, and the one
/// it is launched with as its prompt ([`AgentLaunchConfig::pending_turn`]).
///
/// A resumed agent does not act on a trailing user turn in its session, and a
/// turn both in the file and in the prompt would be taken twice, so for an
/// agent that is resumed every turn but the last is written and the last is
/// the prompt (`specs/Agent-Time-Travel.md`, "Restarting the agent from a
/// SessionMoment"). An agent restored by prompt replay takes every turn from
/// the replay ([`AgentLaunchConfig::replay_turns`]); the file, which only
/// Agent Harbor's readers read, holds them all.
fn split_queued_turns<'a>(
    restore_support: &AgentRestoreSupport,
    queued: &'a [String],
) -> (&'a [String], Option<String>) {
    match restore_support {
        AgentRestoreSupport::Resume => match queued.split_last() {
            Some((last, earlier)) => (earlier, Some(last.clone())),
            None => (queued, None),
        },
        AgentRestoreSupport::Stateless { .. } => (queued, None),
    }
}

/// Whether the session file a snapshot fork writes for `agent` is named by
/// the fork's own fresh ID, so that a file already at its path can only be
/// another session's and the fork must not be written over it
/// ([`write_new_session_file`]).
///
/// goose and opencode keep every session in one database with a fixed name,
/// and the mock and unknown agents write a fixed `forked.jsonl`. A workspace
/// branched from an earlier fork's (a dormant session resumed again, a branch
/// of a branch) already holds the earlier fork's copy there, which the
/// launcher carried into the agent's home without removing it, so their fork
/// replaces it.
fn fork_file_is_named_by_its_id(agent: &AgentType) -> bool {
    !matches!(
        agent,
        AgentType::Goose | AgentType::OpenCode | AgentType::MockAgent | AgentType::Unknown(_)
    )
}

/// Write a fork's session file at `path`, which must not exist yet: a file
/// already there belongs to another session (the parent's, when the fork was
/// given the parent's ID), so finding one is an error
/// ([`ErrorKind::AlreadyExists`]) and the file is left untouched. A write that
/// fails part-way removes what it wrote, so no partial session is left for an
/// agent to resume.
fn write_new_session_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file =
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| {
                std::io::Error::new(
                    error.kind(),
                    format!(
                        "cannot create the fork's session file {}: {error}",
                        path.display()
                    ),
                )
            })?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    if written.is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    written
}

/// A fresh goose session ID in goose's `YYYYMMDD_N` form. goose numbers the
/// sessions of a day from 1, so a random large `N` keeps clear of the IDs it
/// hands out, and of the parent's.
fn goose_fork_session_id(now: DateTime<Utc>) -> String {
    let n = 1_000_000_000 + (Uuid::new_v4().as_u128() % 1_000_000_000) as u64;
    format!("{}_{n}", now.format("%Y%m%d"))
}

fn generate_grok_fork_session_id() -> String {
    Uuid::now_v7().to_string()
}

fn grok_home_for_workspace(workspace: &PreparedWorkspace) -> PathBuf {
    workspace.exec_path.join(GROK_HOME_DIR)
}

fn grok_session_dir_for_workspace(workspace: &PreparedWorkspace, session_id: &str) -> PathBuf {
    grok_home_for_workspace(workspace)
        .join(GROK_SESSIONS_DIR)
        .join(crate::agent_paths::grok_project_dir_name(
            &workspace.exec_path,
        ))
        .join(session_id)
}

// Implement Debug manually to avoid exposing internal details
impl std::fmt::Debug for SessionForker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionForker")
            .field("snapshot_provider_kind", &self.snapshot_provider.kind())
            .field(
                "registered_writers",
                &self.session_writers.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observed_events::{ObservedEvent, ObservedEventKind, SessionMetadata, ToolResult};
    use ah_fs_snapshots_traits::{ProviderCapabilities, SnapshotInfo, SnapshotProviderKind};
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut path = std::env::temp_dir().join("ah_core_session_forker_logs");
            std::fs::create_dir_all(&path).expect("create session forker log directory");
            let timestamp = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid test timestamp")
                .as_nanos();
            path.push(format!(
                "{test_name}-{}-{timestamp}.log",
                std::process::id()
            ));
            let file = std::fs::File::create(&path).expect("create session forker test log");
            Self { file, path }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// Mock snapshot provider for testing.
    ///
    /// Records calls and returns predefined responses for testing the forking workflow.
    struct MockSnapshotProvider {
        /// Recorded branch_from_snapshot calls.
        branch_calls: Mutex<Vec<(String, WorkingCopyMode)>>,
        /// The workspace to return from branch_from_snapshot.
        workspace_to_return: PreparedWorkspace,
        /// Whether to return an error.
        should_error: bool,
        /// Provider kind exposed to production routing guards.
        kind: SnapshotProviderKind,
    }

    impl MockSnapshotProvider {
        fn new(workspace: PreparedWorkspace) -> Self {
            Self {
                branch_calls: Mutex::new(Vec::new()),
                workspace_to_return: workspace,
                should_error: false,
                kind: SnapshotProviderKind::AgentHarborFs,
            }
        }

        fn with_kind(mut self, kind: SnapshotProviderKind) -> Self {
            self.kind = kind;
            self
        }

        #[allow(dead_code)]
        fn with_error(mut self) -> Self {
            self.should_error = true;
            self
        }

        fn get_branch_calls(&self) -> Vec<(String, WorkingCopyMode)> {
            self.branch_calls.lock().unwrap().clone()
        }
    }

    impl FsSnapshotProvider for MockSnapshotProvider {
        fn kind(&self) -> SnapshotProviderKind {
            self.kind.clone()
        }

        fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
            ProviderCapabilities {
                kind: self.kind.clone(),
                score: 100,
                supports_cow_overlay: true,
                notes: vec!["Mock provider".to_string()],
                metadata: std::collections::HashMap::new(),
            }
        }

        fn prepare_writable_workspace(
            &self,
            _repo: &Path,
            _mode: WorkingCopyMode,
        ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
            Ok(self.workspace_to_return.clone())
        }

        fn snapshot_now(
            &self,
            _ws: &PreparedWorkspace,
            label: Option<&str>,
        ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
            Ok(SnapshotRef {
                id: "mock-snapshot-id".to_string(),
                label: label.map(String::from),
                provider: self.kind.clone(),
                meta: std::collections::HashMap::new(),
            })
        }

        fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
            Ok(PathBuf::from("/mock/readonly"))
        }

        fn branch_from_snapshot(
            &self,
            snap: &SnapshotRef,
            mode: WorkingCopyMode,
        ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
            // Record the call
            self.branch_calls.lock().unwrap().push((snap.id.clone(), mode));

            if self.should_error {
                Err(ah_fs_snapshots_traits::Error::provider("Mock branch error"))
            } else {
                Ok(self.workspace_to_return.clone())
            }
        }

        fn list_snapshots(
            &self,
            _directory: &Path,
        ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
            Ok(Vec::new())
        }

        fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
            Ok(())
        }
    }

    /// Mock session writer for testing.
    struct MockSessionWriter {
        agent_type: AgentType,
        /// Recorded generate_session_file calls.
        generate_calls: Mutex<Vec<usize>>,
        /// Recorded inject_message calls.
        inject_calls: Mutex<Vec<String>>,
        /// Whether to return an error.
        should_error: bool,
        /// The native session ID the generated content reports, if any.
        native_session_id: Option<String>,
        /// The session metadata each generate_session_file call received.
        generate_metadata: Mutex<Vec<SessionMetadata>>,
    }

    impl MockSessionWriter {
        fn new(agent_type: AgentType) -> Self {
            Self {
                agent_type,
                generate_calls: Mutex::new(Vec::new()),
                inject_calls: Mutex::new(Vec::new()),
                should_error: false,
                native_session_id: None,
                generate_metadata: Mutex::new(Vec::new()),
            }
        }

        fn with_native_session_id(mut self, id: &str) -> Self {
            self.native_session_id = Some(id.to_string());
            self
        }

        #[allow(dead_code)]
        fn with_error(mut self) -> Self {
            self.should_error = true;
            self
        }

        fn get_generate_calls(&self) -> Vec<usize> {
            self.generate_calls.lock().unwrap().clone()
        }

        fn get_inject_calls(&self) -> Vec<String> {
            self.inject_calls.lock().unwrap().clone()
        }
    }

    impl AgentSessionWriter for MockSessionWriter {
        fn agent_type(&self) -> AgentType {
            self.agent_type.clone()
        }

        fn generate_session_file(
            &self,
            _timeline: &ObservedEventTimeline,
            up_to_event_index: usize,
            session_metadata: &SessionMetadata,
        ) -> crate::Result<SessionFileContent> {
            self.generate_calls.lock().unwrap().push(up_to_event_index);
            self.generate_metadata.lock().unwrap().push(session_metadata.clone());

            if self.should_error {
                Err(crate::Error::generic("Mock generate error"))
            } else {
                let content = format!(
                    r#"{{"type":"mock","events_included":{}}}"#,
                    up_to_event_index
                );
                let content = SessionFileContent::with_auto_checksum(
                    content.into_bytes(),
                    "application/x-jsonlines",
                );
                Ok(match &self.native_session_id {
                    Some(id) => content.with_native_session_id(id.clone()),
                    None => content,
                })
            }
        }

        fn trim_session_file(
            &self,
            _original_path: &Path,
            up_to_event_index: usize,
            _timeline: &ObservedEventTimeline,
        ) -> crate::Result<SessionFileContent> {
            let content = format!(r#"{{"type":"trimmed","index":{}}}"#, up_to_event_index);
            Ok(SessionFileContent::with_auto_checksum(
                content.into_bytes(),
                "application/x-jsonlines",
            ))
        }

        fn inject_message(
            &self,
            session_content: &mut SessionFileContent,
            message: &str,
        ) -> crate::Result<()> {
            self.inject_calls.lock().unwrap().push(message.to_string());

            if self.should_error {
                Err(crate::Error::generic("Mock inject error"))
            } else {
                // Append a mock message entry
                let entry = format!(r#"{{"type":"user","message":"{}"}}"#, message);
                session_content.bytes.push(b'\n');
                session_content.bytes.extend_from_slice(entry.as_bytes());
                session_content.checksum =
                    SessionFileContent::compute_checksum(&session_content.bytes);
                Ok(())
            }
        }

        fn file_extension(&self) -> &'static str {
            "jsonl"
        }

        fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
            PathBuf::from(".mock-agent/sessions")
        }
    }

    /// Helper to create a test workspace.
    fn create_test_workspace() -> PreparedWorkspace {
        let temp_dir = std::env::temp_dir().join("test-fork-workspace");
        PreparedWorkspace {
            exec_path: temp_dir,
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "mock-cleanup-token".to_string(),
        }
    }

    /// Helper to create a test snapshot reference.
    fn create_test_snapshot() -> SnapshotRef {
        SnapshotRef {
            id: "test-snapshot-123".to_string(),
            label: Some("Test snapshot".to_string()),
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: std::collections::HashMap::new(),
        }
    }

    /// Helper to create a test timeline with sample events.
    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "test-session-001".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_git_branch("main")
        .with_model("claude-3-opus-20240229");

        let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

        // Add an agent message event
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll help you with that task.".to_string(),
                is_thinking: false,
            },
            0,
        ));

        // Add a tool execution event
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({"file_path": "/home/user/project/src/main.rs"}),
                result: ToolResult::success("fn main() {\n    println!(\"Hello, world!\");\n}"),
                duration_ms: 15,
            },
            100,
        ));

        // Add another agent message
        timeline.push_event(ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I found the main function in your code.".to_string(),
                is_thinking: false,
            },
            200,
        ));

        timeline
    }

    // ==========================================================================
    // Test: SessionForker creates branch workspace correctly
    // ==========================================================================

    /// Test that SessionForker correctly branches from snapshot to create a writable workspace.
    ///
    /// Verifies:
    /// 1. The snapshot provider's `branch_from_snapshot` is called with correct parameters
    /// 2. The returned workspace is used for session file generation
    /// 3. The workspace mode is CowOverlay for forking
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_forker_creates_branch_workspace() {
        // Setup
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace.clone()));
        let mut forker = SessionForker::new(provider.clone());

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer);

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();

        // Execute
        let result = forker
            .fork_session(
                &snapshot,
                &timeline,
                2,
                "Please continue.",
                AgentType::MockAgent,
            )
            .await;

        // Verify
        assert!(result.is_ok(), "Fork should succeed");
        let forked = result.unwrap();

        // Verify branch_from_snapshot was called with correct parameters
        let branch_calls = provider.get_branch_calls();
        assert_eq!(
            branch_calls.len(),
            1,
            "Should call branch_from_snapshot once"
        );
        assert_eq!(
            branch_calls[0].0, "test-snapshot-123",
            "Should pass snapshot ID"
        );
        assert_eq!(
            branch_calls[0].1,
            WorkingCopyMode::CowOverlay,
            "Should use CowOverlay mode"
        );

        // Verify workspace is returned
        assert_eq!(
            forked.workspace.exec_path, workspace.exec_path,
            "Should return the workspace"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn zfs_session_fork_without_durable_brancher_fails_closed() {
        let mut log = TestLog::new("zfs_session_fork_without_durable_brancher_fails_closed");
        let provider = Arc::new(
            MockSnapshotProvider::new(create_test_workspace()).with_kind(SnapshotProviderKind::Zfs),
        );
        let mut forker = SessionForker::new(provider.clone());
        forker.register_writer(
            AgentType::MockAgent,
            Arc::new(MockSessionWriter::new(AgentType::MockAgent)),
        );

        let error = forker
            .fork_session(
                &create_test_snapshot(),
                &create_test_timeline(),
                2,
                "This must not allocate without durable ownership.",
                AgentType::MockAgent,
            )
            .await
            .expect_err("raw ZFS session fork must be rejected");
        writeln!(
            log.file,
            "error={error:#} raw_calls={:?}",
            provider.get_branch_calls()
        )
        .expect("write session forker test log");

        assert!(
            error.to_string().contains("require a durable workspace brancher"),
            "unexpected error: {error}; log={}",
            log.path.display()
        );
        assert!(
            provider.get_branch_calls().is_empty(),
            "fail-closed guard must precede raw substrate allocation; log={}",
            log.path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_workspace_brancher_bypasses_raw_provider_allocation() {
        let mut log = TestLog::new("durable_workspace_brancher_bypasses_raw_provider_allocation");
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace.clone()));
        let durable_calls = Arc::new(Mutex::new(Vec::new()));
        let durable_calls_out = Arc::clone(&durable_calls);
        let durable_workspace = workspace.clone();
        let brancher: SessionWorkspaceBrancher = Arc::new(move |snapshot, mode| {
            let durable_calls = Arc::clone(&durable_calls_out);
            let workspace = durable_workspace.clone();
            Box::pin(async move {
                durable_calls.lock().unwrap().push((snapshot.id, mode));
                Ok(workspace)
            })
        });
        let mut forker = SessionForker::new(provider.clone()).with_workspace_brancher(brancher);
        forker.register_writer(
            AgentType::MockAgent,
            Arc::new(MockSessionWriter::new(AgentType::MockAgent)),
        );

        let forked = forker
            .fork_session(
                &create_test_snapshot(),
                &create_test_timeline(),
                2,
                "Continue through durable allocation.",
                AgentType::MockAgent,
            )
            .await
            .expect("durable workspace brancher must complete the fork");
        let calls = durable_calls.lock().unwrap().clone();
        writeln!(
            log.file,
            "durable_calls={calls:?} raw_calls={:?} workspace={}",
            provider.get_branch_calls(),
            forked.workspace.exec_path.display()
        )
        .expect("write session forker test log");

        assert_eq!(
            calls,
            vec![("test-snapshot-123".to_string(), WorkingCopyMode::CowOverlay)],
            "durable allocator must receive the exact snapshot and mode; log={}",
            log.path.display()
        );
        assert!(
            provider.get_branch_calls().is_empty(),
            "raw provider allocation must be bypassed when durable allocation is installed; log={}",
            log.path.display()
        );
        assert_eq!(
            forked.workspace.exec_path,
            workspace.exec_path,
            "fork must use the durable allocator's workspace; log={}",
            log.path.display()
        );
    }

    // ==========================================================================
    // Test: SessionForker trims session file correctly
    // ==========================================================================

    /// Test that session file is trimmed to the correct event boundary.
    ///
    /// Verifies:
    /// 1. The session writer's `generate_session_file` is called with the correct event index
    /// 2. Events after the fork point are not included
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_forker_trims_session_file() {
        // Setup
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer.clone());

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();

        // Test fork at event 1 (only first event)
        let result = forker
            .fork_session(
                &snapshot,
                &timeline,
                1,
                "Continue from event 1.",
                AgentType::MockAgent,
            )
            .await;

        assert!(result.is_ok());
        let forked = result.unwrap();

        // Verify generate was called with correct index
        let generate_calls = writer.get_generate_calls();
        assert_eq!(generate_calls.len(), 1);
        assert_eq!(
            generate_calls[0], 1,
            "Should generate session up to event 1"
        );
        assert_eq!(forked.fork_event_index, 1, "Fork index should be 1");

        // Test fork at event 2
        let result = forker
            .fork_session(
                &snapshot,
                &timeline,
                2,
                "Continue from event 2.",
                AgentType::MockAgent,
            )
            .await;

        assert!(result.is_ok());
        let forked = result.unwrap();
        assert_eq!(forked.fork_event_index, 2, "Fork index should be 2");
    }

    // ==========================================================================
    // Test: SessionForker injects message correctly
    // ==========================================================================

    /// Test that user message is correctly injected into the session file.
    ///
    /// Verifies:
    /// 1. The session writer's `inject_message` is called with the user's message
    /// 2. The injected message appears in the final session content
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_forker_injects_message() {
        // Setup
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer.clone());

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();

        let test_message = "Please try a different approach to solving this problem.";

        // Execute
        let result = forker
            .fork_session(&snapshot, &timeline, 2, test_message, AgentType::MockAgent)
            .await;

        // Verify
        assert!(result.is_ok());
        let forked = result.unwrap();

        // A resumed agent takes the injected message as its launch prompt, so
        // it is not also written into the session file.
        let inject_calls = writer.get_inject_calls();
        assert!(
            inject_calls.is_empty(),
            "the pending turn must not be injected into the file: {inject_calls:?}"
        );
        let content_str = forked.session_content.as_str().expect("Content should be valid UTF-8");
        assert!(
            !content_str.contains(test_message),
            "the session file must not carry the pending turn: {content_str}"
        );
        assert_eq!(
            forked.launch_config.pending_turn.as_deref(),
            Some(test_message)
        );
        assert_eq!(
            forked.launch_config.launch_prompt().as_deref(),
            Some(test_message)
        );
    }

    /// A resumed durable inbox must retain user-turn boundaries; concatenating
    /// two queued turns into one prompt changes the conversation semantics.
    /// The earlier turns are injected into the session file in order, and the
    /// last is the prompt the resumed agent is launched with: a resumed agent
    /// does not act on a trailing user turn in its session, and a turn both in
    /// the file and in the prompt would be taken twice.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn queued_resume_messages_are_injected_as_distinct_ordered_turns() {
        let mut log = TestLog::new("queued_resume_messages_are_distinct");
        let temp = tempfile::tempdir().expect("create unique fork workspace");
        let workspace = PreparedWorkspace {
            exec_path: temp.path().to_path_buf(),
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: format!("test-{}", uuid::Uuid::new_v4()),
        };
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);
        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer.clone());
        let queued = vec![
            "first queued turn".to_string(),
            "second queued turn".to_string(),
            "third queued turn".to_string(),
        ];

        let result = forker
            .fork_session_with_messages(
                &create_test_snapshot(),
                &create_test_timeline(),
                2,
                &queued,
                AgentType::MockAgent,
            )
            .await;
        let inject_calls = writer.get_inject_calls();
        let _ = writeln!(
            log.file,
            "queued={queued:?}\ninject_calls={inject_calls:?}\nresult={result:?}"
        );

        let forked = result.expect("ordered multi-turn fork must succeed");
        assert_eq!(
            inject_calls,
            queued[..2],
            "each queued turn but the last must be injected once in order"
        );
        let content = forked.session_content.as_str().expect("mock session is UTF-8");
        let first = content.find("first queued turn").expect("first turn in native session");
        let second = content.find("second queued turn").expect("second turn in native session");
        assert!(
            first < second,
            "native session must preserve durable queue order"
        );
        assert!(
            !content.contains("third queued turn"),
            "the last queued turn is the launch prompt, not a turn in the file: {content}"
        );
        assert!(forked.launch_config.resume_mode);
        assert_eq!(
            forked.launch_config.launch_prompt().as_deref(),
            Some("third queued turn")
        );
    }

    /// A history-only continuation (nothing queued) injects nothing and is
    /// launched without a prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resume_with_nothing_queued_has_no_launch_prompt() {
        let provider = Arc::new(MockSnapshotProvider::new(create_test_workspace()));
        let mut forker = SessionForker::new(provider);
        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer.clone());

        let forked = forker
            .fork_session_with_messages(
                &create_test_snapshot(),
                &create_test_timeline(),
                2,
                &[],
                AgentType::MockAgent,
            )
            .await
            .expect("history-only fork");

        assert!(writer.get_inject_calls().is_empty());
        assert_eq!(forked.launch_config.pending_turn, None);
        assert_eq!(forked.launch_config.launch_prompt(), None);
    }

    // ==========================================================================
    // Test: SessionForker computes session path correctly
    // ==========================================================================

    /// Test that session paths are computed correctly for different agent types.
    ///
    /// Verifies each agent type gets the expected session file path within the workspace.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_forker_compute_session_path() {
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace.clone()));
        let forker = SessionForker::new(provider);
        let normalize = |path: &std::path::Path| path.to_string_lossy().replace('\\', "/");

        // Test Claude Code path
        let claude_path = forker
            .compute_session_path(&workspace, &AgentType::ClaudeCode)
            .expect("Should compute Claude path");
        // `claude --resume <id>` finds `projects/<slug of its cwd>/<id>.jsonl`.
        let project = dunce::canonicalize(&workspace.exec_path)
            .unwrap_or_else(|_| workspace.exec_path.clone());
        assert_eq!(
            claude_path,
            crate::agent_paths::claude_project_session_path(
                &workspace.exec_path,
                &project,
                "forked"
            ),
            "Claude path should be under .claude/projects/<slug>: {}",
            normalize(&claude_path)
        );

        // Test Codex path: `codex resume <uuid>` finds the rollout by the
        // thread ID in its name, in the dated layout under CODEX_HOME.
        let thread_id = "0199f0a0-1111-7222-8333-444455556666";
        let started_at = chrono::DateTime::parse_from_rfc3339("2026-10-18T07:05:09Z")
            .expect("timestamp")
            .with_timezone(&chrono::Utc);
        let mut metadata = SessionMetadata::new(thread_id.to_string(), workspace.exec_path.clone());
        metadata.started_at = started_at;
        let codex_path = forker
            .compute_session_path_for_metadata(&workspace, &AgentType::Codex, &metadata, None)
            .expect("Should compute Codex path");
        assert_eq!(
            codex_path,
            workspace.exec_path.join(".codex").join(
                "sessions/2026/10/18/rollout-2026-10-18T07-05-09-0199f0a0-1111-7222-8333-444455556666.jsonl"
            ),
        );
        let minted = "0199f0a0-2222-7222-8333-444455556666";
        let codex_path = forker
            .compute_session_path_for_metadata(
                &workspace,
                &AgentType::Codex,
                &metadata,
                Some(minted),
            )
            .expect("Should compute Codex path");
        assert!(
            normalize(&codex_path).ends_with(&format!("-{minted}.jsonl")),
            "the writer's thread ID names the rollout: {}",
            codex_path.display()
        );

        // Test Goose path. Current goose persists a single SQLite `sessions.db`
        // under its PLATFORM data dir (`.local/share/goose/sessions` on unix,
        // `AppData/Roaming/Block/goose/data/sessions` on Windows) and resumes
        // only from it, so the forked session must land there with the `db`
        // extension (mirrors `ah_agents::goose::GooseSessionWriter::
        // {file_extension,storage_pattern}`, which shares `agent_paths`).
        let goose_path = forker
            .compute_session_path(&workspace, &AgentType::Goose)
            .expect("Should compute Goose path");
        let goose_norm = normalize(&goose_path);
        let goose_expected_tail = if cfg!(windows) {
            "AppData/Roaming/Block/goose/data/sessions/sessions.db"
        } else {
            ".local/share/goose/sessions/sessions.db"
        };
        assert!(
            goose_norm.ends_with(goose_expected_tail),
            "Goose path should be the SQLite sessions.db under {goose_expected_tail}: {}",
            goose_path.display()
        );
        assert_eq!(
            goose_path.extension().and_then(|e| e.to_str()),
            Some("db"),
            "Goose forked session must use the SQLite `db` extension: {}",
            goose_path.display()
        );

        // Test OpenCode path. Current opencode persists a single SQLite
        // `opencode.db` under `.local/share/opencode` and resumes only from it
        // (mirrors
        // `ah_agents::opencode_session::OpenCodeSessionWriter::{file_extension,storage_pattern}`).
        let opencode_path = forker
            .compute_session_path(&workspace, &AgentType::OpenCode)
            .expect("Should compute OpenCode path");
        let opencode_norm = normalize(&opencode_path);
        assert!(
            opencode_norm.ends_with(".local/share/opencode/opencode.db"),
            "OpenCode path should be the SQLite opencode.db under .local/share/opencode: {}",
            opencode_path.display()
        );
        assert_eq!(
            opencode_path.extension().and_then(|e| e.to_str()),
            Some("db"),
            "OpenCode forked session must use the SQLite `db` extension: {}",
            opencode_path.display()
        );

        // Test MockAgent path
        let mock_path = forker
            .compute_session_path(&workspace, &AgentType::MockAgent)
            .expect("Should compute MockAgent path");
        assert!(
            normalize(&mock_path).contains(".mock-agent/sessions/forked.jsonl"),
            "MockAgent path should be under .mock-agent/sessions: {}",
            mock_path.display()
        );

        // Test Unknown agent path
        let unknown_path = forker
            .compute_session_path(&workspace, &AgentType::Unknown("custom-agent".to_string()))
            .expect("Should compute Unknown agent path");
        assert!(
            normalize(&unknown_path).contains(".custom-agent/sessions/forked.jsonl"),
            "Unknown agent path should use agent name: {}",
            unknown_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_fork_uses_uuid_resume_and_session_directory_layout() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let workspace_path = temp_dir.path().join("fork workspace");
        std::fs::create_dir_all(&workspace_path).expect("workspace dir");
        let workspace = PreparedWorkspace {
            exec_path: workspace_path.clone(),
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "grok-fork-cleanup".to_string(),
        };
        let provider = Arc::new(MockSnapshotProvider::new(workspace.clone()));
        let mut forker = SessionForker::new(provider);
        forker.register_writer(
            AgentType::Grok,
            Arc::new(MockSessionWriter::new(AgentType::Grok)),
        );

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();
        let forked = forker
            .fork_session(
                &snapshot,
                &timeline,
                2,
                "Continue this Grok branch.",
                AgentType::Grok,
            )
            .await
            .expect("grok fork");

        let resume_id = forked.launch_config.resume_identifier.as_deref().expect("grok resume id");
        let parsed_uuid = Uuid::parse_str(resume_id).expect("resume id is uuid");
        assert_eq!(parsed_uuid.get_version_num(), 7);

        let encoded_cwd = crate::agent_paths::grok_project_dir_name(&workspace_path);
        let expected_session_dir = workspace_path
            .join(GROK_HOME_DIR)
            .join(GROK_SESSIONS_DIR)
            .join(encoded_cwd)
            .join(resume_id);
        assert_eq!(
            forked.session_file_path,
            expected_session_dir.join(GROK_CHAT_HISTORY_FILE)
        );
        assert!(
            !forked
                .session_file_path
                .to_string_lossy()
                .contains("sessions/forked/chat_history.jsonl"),
            "Grok fork must not use the old ad-hoc sessions/forked path"
        );

        for companion in ["updates.jsonl", "summary.json", "rewind_points.jsonl"] {
            assert!(
                expected_session_dir.join(companion).is_file(),
                "missing Grok companion file {companion}"
            );
        }
        let summary: serde_json::Value = serde_json::from_slice(
            &std::fs::read(expected_session_dir.join("summary.json")).expect("summary"),
        )
        .expect("summary json");
        assert_eq!(summary["info"]["id"], resume_id);
        assert_eq!(
            summary["info"]["cwd"],
            workspace_path.to_string_lossy().as_ref()
        );

        let args = forked.launch_config.to_cli_args().unwrap();
        let resume_pos = args.iter().position(|arg| arg == "--resume").expect("--resume arg");
        assert_eq!(
            args.get(resume_pos + 1).map(String::as_str),
            Some(resume_id),
            "Grok must resume by UUID, not by chat_history path"
        );
        assert!(
            !args.contains(&forked.session_file_path.to_string_lossy().to_string()),
            "Grok launch args must not pass the chat_history path to --resume"
        );
        // The launcher carries the session into the GROK_HOME Grok runs with,
        // where its credentials are (`ah_agents::resumed_session`); the launch
        // names no GROK_HOME or HOME of its own.
        assert!(
            forked.launch_config.env_vars.is_empty(),
            "{:?}",
            forked.launch_config.env_vars
        );
    }

    /// Gemini's `ProjectRegistry.normalizePath()`, re-derived here from the
    /// upstream JS rather than by calling the product helper, so the tests
    /// below constrain the product instead of agreeing with it:
    ///
    /// ```js
    /// normalizePath(projectPath) {
    ///   let resolved = path.resolve(projectPath);
    ///   if (os.platform() === "win32") resolved = resolved.toLowerCase();
    ///   return resolved;
    /// }
    /// ```
    ///
    /// Byte-identical in bundled `@google/gemini-cli` 0.43.0 through 0.50.0.
    fn expected_gemini_registry_key(project_path: &Path) -> String {
        let resolved = dunce::canonicalize(project_path)
            .unwrap_or_else(|_| project_path.to_path_buf())
            .to_string_lossy()
            .into_owned();
        if cfg!(windows) {
            resolved.to_lowercase()
        } else {
            resolved
        }
    }

    /// The pre-seeded Gemini registry key (and both `.project_root` ownership
    /// markers) must be the spelling real gemini LOOKS UP, not the spelling the
    /// caller happened to hand us.
    ///
    /// Regression. `prepare_gemini_session_path` used to key `projects.json` by
    /// `project_path.to_string_lossy()` verbatim, documented as "the EXACT
    /// project-root string, with no case folding on any platform". That is
    /// inverted on Windows: gemini's `ProjectRegistry.normalizePath()`
    /// lower-cases on `win32`, so the CLI looks up a key AH never wrote, claims
    /// a brand-new slug, and `--resume <session-id>` finds no session — the
    /// exact failure the old comment believed it was preventing.
    ///
    /// The fixture path carries an upper-case component, so on Windows the old
    /// verbatim behavior produces a key that is byte-different from the asserted
    /// one and every assertion below fails. Off Windows the same assertions pin
    /// the mirror-image mistake: gemini's registry does NOT fold on macOS or
    /// Linux, so a fix that folded everywhere case-insensitive (or everywhere,
    /// full stop) would break the "the mixed case survives" assertion here.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn gemini_registry_key_is_the_spelling_gemini_looks_up() {
        let mut log = TestLog::new("gemini_registry_key_is_the_spelling_gemini_looks_up");
        let temp_dir = tempfile::tempdir().expect("tempdir");
        // `HOME` and the project root are DISTINCT here, unlike the fork flow
        // where the workspace doubles as both — the key must describe the
        // project, never the home.
        let home = temp_dir.path().join("home");
        let workspace = temp_dir.path().join("MiXeD-Case Gemini Project");
        std::fs::create_dir_all(&home).expect("home dir");
        std::fs::create_dir_all(&workspace).expect("workspace dir");

        let session_path = prepare_gemini_session_path(
            &home,
            &workspace,
            "11111111-2222-3333-4444-555555555555",
            DateTime::<Utc>::from_timestamp(1_700_000_000, 0).expect("fixed test timestamp"),
        )
        .expect("prepare gemini session path");

        let expected_key = expected_gemini_registry_key(&workspace);
        let real_cased = dunce::canonicalize(&workspace)
            .expect("canonicalize workspace")
            .to_string_lossy()
            .into_owned();

        let registry: serde_json::Value = serde_json::from_slice(
            &std::fs::read(home.join(".gemini/projects.json")).expect("read registry"),
        )
        .expect("parse registry");
        let projects = registry["projects"].as_object().expect("projects object");

        writeln!(
            log.file,
            "workspace={}\nexpected_key={expected_key}\nreal_cased={real_cased}\n\
             registry={registry}\nsession={}",
            workspace.display(),
            session_path.display(),
        )
        .expect("write gemini key diagnostics");

        assert_eq!(
            projects.keys().collect::<Vec<_>>(),
            vec![&expected_key],
            "projects.json must be keyed exactly by ProjectRegistry.normalizePath(cwd)"
        );
        let slug = projects[&expected_key].as_str().expect("registered slug").to_string();

        // Both ownership markers gemini's `ensureOwnershipMarkers` maintains
        // carry the SAME normalized spelling; gemini re-normalizes what it reads
        // back and compares for equality, so a differently-cased marker on
        // Windows makes it treat the slug as owned by a foreign project.
        for marker in [
            home.join(".gemini/tmp").join(&slug).join(GEMINI_PROJECT_ROOT_FILE),
            home.join(".gemini/history").join(&slug).join(GEMINI_PROJECT_ROOT_FILE),
        ] {
            assert_eq!(
                std::fs::read_to_string(&marker).expect("read ownership marker"),
                expected_key,
                "{} must hold the normalized project root",
                marker.display()
            );
        }

        if cfg!(windows) {
            assert_eq!(expected_key, real_cased.to_lowercase());
            assert_ne!(
                expected_key, real_cased,
                "fixture must have a foldable component, or this proves nothing"
            );
            assert!(
                !projects.contains_key(&real_cased),
                "a real-cased key is one gemini never looks up on Windows"
            );
        } else {
            assert_eq!(
                expected_key, real_cased,
                "gemini's registry does not fold off Windows"
            );
            assert!(
                expected_key.contains("MiXeD-Case Gemini Project"),
                "the mixed case must survive verbatim off Windows: {expected_key}"
            );
        }

        // The slug side is independent of the key spelling: gemini slugifies the
        // basename (lower-case, non-alphanumerics collapsed to `-`).
        assert_eq!(slug, "mixed-case-gemini-project");
        assert_eq!(
            session_path.parent(),
            Some(home.join(".gemini/tmp").join(&slug).join("chats").as_path()),
            "the session must land in the chats dir gemini scans for --resume"
        );

        // Idempotent: re-preparing the same project reuses the slug rather than
        // claiming a second one, which only holds if the key round-trips.
        let again = prepare_gemini_session_path(
            &home,
            &workspace,
            "11111111-2222-3333-4444-555555555555",
            DateTime::<Utc>::from_timestamp(1_700_000_000, 0).expect("fixed test timestamp"),
        )
        .expect("re-prepare gemini session path");
        assert_eq!(again, session_path);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn gemini_fork_registers_native_session_and_resumes_by_id() {
        let mut log = TestLog::new("gemini_fork_registers_native_session_and_resumes_by_id");
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let workspace_path = temp_dir.path().join("Fork Gemini Workspace");
        std::fs::create_dir_all(&workspace_path).expect("workspace dir");
        let workspace = PreparedWorkspace {
            exec_path: workspace_path.clone(),
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "gemini-fork-cleanup".to_string(),
        };
        let provider = Arc::new(MockSnapshotProvider::new(workspace.clone()));
        let mut forker = SessionForker::new(provider);
        forker.register_writer(
            AgentType::Gemini,
            Arc::new(MockSessionWriter::new(AgentType::Gemini)),
        );

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();
        let forked = forker
            .fork_session(
                &snapshot,
                &timeline,
                2,
                "Continue this Gemini branch.",
                AgentType::Gemini,
            )
            .await
            .expect("Gemini fork");

        let registry_path = workspace_path.join(".gemini/projects.json");
        let registry: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&registry_path).expect("read Gemini project registry"),
        )
        .expect("parse Gemini project registry");
        // Derived independently of the product helper, straight from gemini's
        // `ProjectRegistry.normalizePath()`: `path.resolve`, lower-cased on
        // win32 only. See `gemini_registry_key_is_the_spelling_gemini_looks_up`.
        let project_key = expected_gemini_registry_key(&workspace_path);
        let slug = registry["projects"][project_key.as_str()]
            .as_str()
            .expect("registered Gemini project slug");
        let args = forked.launch_config.to_cli_args().unwrap();
        writeln!(
            log.file,
            "workspace={}\nregistry={}\nslug={}\nsession={}\nargs={args:?}\nenv={:?}",
            workspace_path.display(),
            registry_path.display(),
            slug,
            forked.session_file_path.display(),
            forked.launch_config.env_vars,
        )
        .expect("write Gemini fork diagnostics");

        assert_eq!(slug, "fork-gemini-workspace");
        assert!(forked.session_file_path.is_file());
        assert_eq!(
            forked.session_file_path.parent(),
            Some(workspace_path.join(".gemini/tmp/fork-gemini-workspace/chats").as_path())
        );
        for marker in [
            workspace_path.join(".gemini/tmp/fork-gemini-workspace/.project_root"),
            workspace_path.join(".gemini/history/fork-gemini-workspace/.project_root"),
        ] {
            assert_eq!(
                std::fs::read_to_string(marker).expect("read Gemini ownership marker"),
                project_key
            );
        }
        assert_eq!(
            registry["projects"].as_object().expect("projects object").len(),
            1,
            "the fork must register the workspace under exactly one key"
        );

        // A fork is a new session: it resumes by a fresh ID, never the
        // recorded one, which in a Gemini home shared with the parent names
        // the parent's session.
        let resume_pos = args.iter().position(|arg| arg == "--resume").expect("--resume arg");
        let resume_id = args.get(resume_pos + 1).expect("resume id");
        assert_ne!(resume_id, "test-session-001");
        assert_eq!(
            forked.launch_config.resume_identifier.as_deref(),
            Some(resume_id.as_str())
        );
        Uuid::parse_str(resume_id).expect("a UUID session id");
        assert!(
            forked
                .session_file_path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains(&resume_id[..8])),
            "the transcript is named after the fork's ID: {}",
            forked.session_file_path.display()
        );
        assert!(!args.iter().any(|arg| arg == "--session-file"));
        assert!(!args.iter().any(|arg| arg == "--cwd"));
        assert!(!args.iter().any(|arg| arg.ends_with(".jsonl")));
        // The launcher carries the session into the Gemini home it runs the
        // agent with; the launch points no HOME at the workspace.
        assert!(
            forked.launch_config.env_vars.is_empty(),
            "{:?}",
            forked.launch_config.env_vars
        );
    }

    // ==========================================================================
    // Test: Proper error for unregistered agent types
    // ==========================================================================

    /// Test that proper error is returned for unregistered agent types.
    ///
    /// Verifies:
    /// 1. ForkError::UnsupportedAgent is returned when no writer is registered
    /// 2. The error contains the agent type information
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_fork_error_unsupported_agent() {
        // Setup - forker with NO registered writers
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let forker = SessionForker::new(provider);

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();

        // Execute - try to fork with unregistered agent type
        let result = forker
            .fork_session(
                &snapshot,
                &timeline,
                2,
                "This should fail.",
                AgentType::ClaudeCode,
            )
            .await;

        // Verify
        assert!(
            result.is_err(),
            "Should return error for unregistered agent"
        );
        let err = result.unwrap_err();

        match err {
            ForkError::UnsupportedAgent(agent_type) => {
                assert_eq!(
                    agent_type,
                    AgentType::ClaudeCode,
                    "Error should contain the agent type"
                );
            }
            other => panic!("Expected UnsupportedAgent error, got: {:?}", other),
        }
    }

    // ==========================================================================
    // Test: Event index out of bounds
    // ==========================================================================

    /// Test that proper error is returned when event index is out of bounds.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_fork_error_event_index_out_of_bounds() {
        // Setup
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer);

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline(); // Has 3 events

        // Execute - try to fork at event 100 (out of bounds)
        let result = forker
            .fork_session(
                &snapshot,
                &timeline,
                100,
                "This should fail.",
                AgentType::MockAgent,
            )
            .await;

        // Verify
        assert!(
            result.is_err(),
            "Should return error for out of bounds index"
        );
        let err = result.unwrap_err();

        match err {
            ForkError::EventIndexOutOfBounds { requested, max } => {
                assert_eq!(requested, 100, "Should report requested index");
                assert_eq!(max, 3, "Should report max index");
            }
            other => panic!("Expected EventIndexOutOfBounds error, got: {:?}", other),
        }
    }

    // ==========================================================================
    // Test: AgentLaunchConfig creation and CLI args
    // ==========================================================================

    /// Test AgentLaunchConfig creation and CLI argument generation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_launch_config() {
        let config = AgentLaunchConfig::new_for_fork(
            AgentType::ClaudeCode,
            PathBuf::from("/workspace"),
            PathBuf::from("/workspace/.claude/session.jsonl"),
        );

        assert_eq!(config.agent_type, AgentType::ClaudeCode);
        assert!(config.resume_mode);
        assert!(config.extra_args.is_empty());
        assert!(config.resume_identifier.is_none());
        assert!(config.env_vars.is_empty());

        // Claude Code resumes by its session UUID (the registry recipe);
        // without one the resume is refused, never handed the file's path.
        assert!(matches!(
            config.to_cli_args(),
            Err(ResumeArgsError::MissingNativeId { .. })
        ));
        let args = config
            .with_resume_identifier("0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b")
            .to_cli_args()
            .unwrap();
        assert_eq!(
            args,
            [
                "--resume",
                "0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b",
                "--cwd",
                "/workspace"
            ]
        );
    }

    /// Test AgentLaunchConfig with extra arguments.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_launch_config_with_extra_args() {
        let config = AgentLaunchConfig::new_for_fork(
            AgentType::ClaudeCode,
            PathBuf::from("/workspace"),
            PathBuf::from("/workspace/.claude/session.jsonl"),
        )
        .with_resume_identifier("0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b")
        .with_extra_args(vec!["--model", "claude-sonnet"]);

        let args = config.to_cli_args().unwrap();
        assert!(args.contains(&"--model".to_string()));
        assert!(args.contains(&"claude-sonnet".to_string()));
    }

    // ==========================================================================
    // Test: SessionForker writer registration
    // ==========================================================================

    /// Test session writer registration and lookup.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_forker_writer_registration() {
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        // Initially no writers
        assert!(!forker.has_writer(&AgentType::ClaudeCode));
        assert!(!forker.has_writer(&AgentType::MockAgent));

        // Register a writer
        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer.clone());

        // Now has the writer
        assert!(forker.has_writer(&AgentType::MockAgent));
        assert!(!forker.has_writer(&AgentType::ClaudeCode));

        // Can retrieve the writer
        let retrieved = forker.get_writer(&AgentType::MockAgent);
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().agent_type(), AgentType::MockAgent);

        // List registered types
        let types: Vec<_> = forker.registered_agent_types().collect();
        assert_eq!(types.len(), 1);
        assert!(types.contains(&&AgentType::MockAgent));
    }

    // ==========================================================================
    // Test: ForkedSession helper methods
    // ==========================================================================

    /// Test ForkedSession cleanup token accessor.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_forked_session_cleanup_token() {
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer);

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();

        let forked = forker
            .fork_session(
                &snapshot,
                &timeline,
                1,
                "Test message",
                AgentType::MockAgent,
            )
            .await
            .expect("Fork should succeed");

        assert_eq!(
            forked.cleanup_token(),
            "mock-cleanup-token",
            "Should return cleanup token"
        );
    }

    // ==========================================================================
    // Test: Edge cases
    // ==========================================================================

    /// Test forking at event 0 (empty session).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_fork_at_event_zero() {
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer.clone());

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline();

        // Fork at event 0 (empty session, just the injected message)
        let result = forker
            .fork_session(
                &snapshot,
                &timeline,
                0,
                "Start fresh.",
                AgentType::MockAgent,
            )
            .await;

        assert!(result.is_ok(), "Should succeed at event 0");
        let forked = result.unwrap();
        assert_eq!(forked.fork_event_index, 0);

        let generate_calls = writer.get_generate_calls();
        assert_eq!(generate_calls[0], 0, "Should generate with 0 events");
    }

    /// Test forking at the last event (all events included).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_fork_at_last_event() {
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer.clone());

        let snapshot = create_test_snapshot();
        let timeline = create_test_timeline(); // 3 events

        // Fork at event 3 (all events included)
        let result = forker
            .fork_session(
                &snapshot,
                &timeline,
                3,
                "Continue after all events.",
                AgentType::MockAgent,
            )
            .await;

        assert!(result.is_ok(), "Should succeed at last event");
        let forked = result.unwrap();
        assert_eq!(forked.fork_event_index, 3);

        let generate_calls = writer.get_generate_calls();
        assert_eq!(generate_calls[0], 3, "Should generate with all 3 events");
    }

    // ==========================================================================
    // Test: Debug implementation
    // ==========================================================================

    /// Test Debug implementation doesn't expose sensitive details.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_forker_debug() {
        let workspace = create_test_workspace();
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);

        let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
        forker.register_writer(AgentType::MockAgent, writer);

        let debug_str = format!("{:?}", forker);
        assert!(debug_str.contains("SessionForker"));
        assert!(debug_str.contains("AgentHarborFs")); // Provider kind
        assert!(debug_str.contains("MockAgent")); // Registered writer
    }

    // ==========================================================================
    // Test: ForkError display messages
    // ==========================================================================

    /// Test that ForkError display messages are informative.
    #[test]
    #[serial_test::parallel(env)]
    fn test_fork_error_display() {
        let err = ForkError::UnsupportedAgent(AgentType::ClaudeCode);
        assert!(err.to_string().contains("Unsupported agent type"));
        assert!(err.to_string().contains("ClaudeCode"));

        let err = ForkError::EventIndexOutOfBounds {
            requested: 100,
            max: 5,
        };
        assert!(err.to_string().contains("100"));
        assert!(err.to_string().contains("5"));

        let err = ForkError::EmptyTimeline;
        assert!(err.to_string().contains("empty timeline"));

        let err = ForkError::SessionPathComputation("test error".to_string());
        assert!(err.to_string().contains("test error"));
    }

    // ==========================================================================
    // Test: CLI args for different agent types
    // ==========================================================================

    /// Test CLI argument generation for different agent types.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cli_args_for_different_agents() {
        // Codex resumes with the `resume <uuid>` subcommand; it has no
        // `--session` and is never handed the rollout's path.
        let config = AgentLaunchConfig::new_for_fork(
            AgentType::Codex,
            PathBuf::from("/workspace"),
            PathBuf::from(
                "/workspace/.codex/sessions/2026/10/18/rollout-2026-10-18T07-05-09-0199f0a0-1111-7222-8333-444455556666.jsonl",
            ),
        );
        assert!(
            matches!(
                config.to_cli_args(),
                Err(ResumeArgsError::MissingNativeId { .. })
            ),
            "without an ID codex is refused, never told to resume the most recent thread"
        );
        let args = config
            .with_resume_identifier("0199f0a0-1111-7222-8333-444455556666")
            .to_cli_args()
            .unwrap();
        assert_eq!(
            args,
            [
                "resume",
                "0199f0a0-1111-7222-8333-444455556666",
                "--cwd",
                "/workspace"
            ]
        );

        // Goose resumes with `--resume --session-id <id>`; it has no
        // `--session` and is never handed the store's path.
        let config = AgentLaunchConfig::new_for_fork(
            AgentType::Goose,
            PathBuf::from("/workspace"),
            PathBuf::from("/workspace/.local/share/goose/sessions/sessions.db"),
        );
        assert!(
            matches!(
                config.to_cli_args(),
                Err(ResumeArgsError::MissingNativeId { .. })
            ),
            "without an ID goose is refused, never told to resume the most recent session"
        );
        let args = config.with_resume_identifier("20260101_1").to_cli_args().unwrap();
        assert_eq!(
            args,
            [
                "--resume",
                "--session-id",
                "20260101_1",
                "--cwd",
                "/workspace"
            ]
        );

        // OpenCode continues a session by ID with `--session <id>`; it has
        // no `--resume` and no file-path form.
        let config = AgentLaunchConfig::new_for_fork(
            AgentType::OpenCode,
            PathBuf::from("/workspace"),
            PathBuf::from("/workspace/.local/share/opencode/opencode.db"),
        )
        .with_resume_identifier("ses_fork01");
        let args = config.to_cli_args().unwrap();
        let session_pos = args.iter().position(|arg| arg == "--session").expect("--session");
        assert_eq!(
            args.get(session_pos + 1).map(String::as_str),
            Some("ses_fork01")
        );
        assert!(!args.contains(&"--resume".to_string()), "{args:?}");
        assert!(
            !args.iter().any(|arg| arg.ends_with("opencode.db")),
            "opencode must not be handed the database path: {args:?}"
        );
    }

    /// `agy` has no `--resume`: it resumes only by `--conversation=<id>`
    /// from a `conversations/<id>.db` store no fork writes. Even a launch
    /// config forced into resume mode must not emit a resume flag for it.
    #[test]
    #[serial_test::parallel(env)]
    fn antigravity_launch_config_never_emits_a_resume_flag() {
        let transcript = PathBuf::from(
            "/workspace/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/\
             transcript_full.jsonl",
        );
        let plain = AgentLaunchConfig::new_for_fork(
            AgentType::AntiGravity,
            PathBuf::from("/workspace"),
            transcript.clone(),
        );
        let with_id = plain.clone().with_resume_identifier("conv-1");
        for config in [plain, with_id] {
            assert!(config.resume_mode);
            // The registry has agy's recipe but no writer for the store it
            // reads, so a forced resume is refused rather than rendered.
            let refused = config.to_cli_args();
            assert!(
                matches!(&refused, Err(ResumeArgsError::NoRecipe { refusal, .. })
                    if refusal.contains("conversations/<id>.db")),
                "AntiGravity launch args must carry no resume flag: {refused:?}"
            );
        }
    }

    /// The restore catalog declares AntiGravity (and Copilot) stateless and
    /// every agent with a resume spelling resumable.
    #[test]
    #[serial_test::parallel(env)]
    fn restore_support_catalog_declares_antigravity_stateless() {
        assert!(matches!(
            agent_restore_support(&AgentType::AntiGravity),
            AgentRestoreSupport::Stateless { reason } if reason.contains("conversations/<id>.db")
        ));
        assert!(matches!(
            agent_restore_support(&AgentType::Copilot),
            AgentRestoreSupport::Stateless { .. }
        ));
        for agent in [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Goose,
            AgentType::OpenCode,
            AgentType::Gemini,
            AgentType::Qwen,
            AgentType::Grok,
            AgentType::MockAgent,
        ] {
            assert_eq!(
                agent_restore_support(&agent),
                AgentRestoreSupport::Resume,
                "{agent:?}"
            );
        }
    }

    /// Restoring an AntiGravity session takes the prompt-replay path with a
    /// warning (Agent-Time-Travel.md, "Restarting the agent from a
    /// SessionMoment"): the agent is launched fresh, not in resume mode, and
    /// the user turns up to the fork point plus the queued turns are replayed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_restore_falls_back_to_replay_with_a_warning() {
        let mut log = TestLog::new("antigravity_restore_falls_back_to_replay_with_a_warning");
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let workspace = PreparedWorkspace {
            exec_path: temp_dir.path().to_path_buf(),
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "agy-fork-cleanup".to_string(),
        };
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);
        forker.register_writer(
            AgentType::AntiGravity,
            Arc::new(MockSessionWriter::new(AgentType::AntiGravity)),
        );

        let mut timeline = create_test_timeline();
        timeline.events.insert(
            0,
            ObservedEvent::new(
                "user-001".to_string(),
                ObservedEventKind::UserMessage {
                    content: "Read main.rs".to_string(),
                },
                0,
            ),
        );
        timeline.push_event(ObservedEvent::new(
            "user-002".to_string(),
            ObservedEventKind::UserMessage {
                content: "after the fork point".to_string(),
            },
            300,
        ));
        let forked = forker
            .fork_session_with_messages(
                &create_test_snapshot(),
                &timeline,
                4,
                &["Try another approach".to_string()],
                AgentType::AntiGravity,
            )
            .await
            .expect("AntiGravity restore");
        let args = forked.launch_config.to_cli_args().unwrap();
        writeln!(
            log.file,
            "method={:?} warning={:?} args={args:?} turns={:?}",
            forked.restore_method, forked.restore_warning, forked.launch_config.replay_turns
        )
        .expect("write test log");

        assert_eq!(forked.restore_method, RestoreMethod::Replay);
        assert_eq!(forked.restore_method.as_str(), "replay");
        let warning = forked.restore_warning.as_deref().expect("replay fallback warns");
        assert!(
            warning.contains("AntiGravity") && warning.contains("falling back to prompt replay"),
            "{warning}"
        );
        assert!(
            !forked.launch_config.resume_mode,
            "a replay launch is not in resume mode"
        );
        assert!(
            !args.iter().any(|arg| arg == "--resume" || arg.starts_with("--conversation")),
            "{args:?}"
        );
        assert_eq!(
            forked.launch_config.replay_turns,
            vec![
                "Read main.rs".to_string(),
                "Try another approach".to_string()
            ],
            "user turns up to the fork point, then the queued turns"
        );
        assert_eq!(
            forked.launch_config.replay_prompt().as_deref(),
            Some("Read main.rs\n\nTry another approach")
        );
        assert_eq!(
            forked.launch_config.pending_turn, None,
            "a replay restore replays the injected turn rather than holding it back"
        );
        assert_eq!(
            forked.launch_config.launch_prompt(),
            forked.launch_config.replay_prompt()
        );
        assert!(
            forked.session_file_path.ends_with(ANTIGRAVITY_FORK_TRANSCRIPT_FILE_NAME),
            "the transcript is still written for Agent Harbor's readers"
        );
    }

    /// A resumable agent is restored by resume: no warning, no replay turns.
    /// OpenCode resumes by the ID its writer stored the session under.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn opencode_restore_resumes_by_the_written_session_id() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let workspace = PreparedWorkspace {
            exec_path: temp_dir.path().to_path_buf(),
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "opencode-fork-cleanup".to_string(),
        };
        let provider = Arc::new(MockSnapshotProvider::new(workspace));
        let mut forker = SessionForker::new(provider);
        forker.register_writer(
            AgentType::OpenCode,
            Arc::new(
                MockSessionWriter::new(AgentType::OpenCode).with_native_session_id("ses_written"),
            ),
        );
        let forked = forker
            .fork_session(
                &create_test_snapshot(),
                &create_test_timeline(),
                2,
                "Continue",
                AgentType::OpenCode,
            )
            .await
            .expect("OpenCode restore");

        assert_eq!(forked.restore_method, RestoreMethod::Resume);
        assert_eq!(forked.restore_warning, None);
        assert!(forked.launch_config.resume_mode);
        assert!(forked.launch_config.replay_turns.is_empty());
        let args = forked.launch_config.to_cli_args().unwrap();
        let session_pos = args.iter().position(|arg| arg == "--session").expect("--session");
        assert_eq!(
            args.get(session_pos + 1).map(String::as_str),
            Some("ses_written")
        );
    }

    /// A Codex fork is written where `codex resume <uuid>` finds it: under
    /// the workspace's `.codex` (named as the fork's CODEX_HOME), in the
    /// dated `rollout-<timestamp>-<uuid>.jsonl` layout, named after the
    /// thread ID the writer reports, which the launch resumes. The rollout
    /// records the fork's own directory and a fresh thread ID.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn codex_restore_resumes_the_written_thread_by_uuid() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let workspace = PreparedWorkspace {
            exec_path: temp_dir.path().to_path_buf(),
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "codex-fork-cleanup".to_string(),
        };
        let provider = Arc::new(MockSnapshotProvider::new(workspace.clone()));
        let mut forker = SessionForker::new(provider);
        let thread_id = "0199f0a0-3333-7222-8333-444455556666";
        let writer =
            Arc::new(MockSessionWriter::new(AgentType::Codex).with_native_session_id(thread_id));
        forker.register_writer(AgentType::Codex, writer.clone());
        let timeline = create_test_timeline();
        let forked = forker
            .fork_session(
                &create_test_snapshot(),
                &timeline,
                2,
                "Continue",
                AgentType::Codex,
            )
            .await
            .expect("Codex restore");

        assert_eq!(forked.restore_method, RestoreMethod::Resume);
        assert_eq!(forked.restore_warning, None);
        let codex_home = workspace.exec_path.join(".codex");
        assert_eq!(
            forked.session_file_path,
            codex_home.join(crate::agent_paths::codex_rollout_relative_path(
                thread_id,
                timeline.session.started_at,
            ))
        );
        assert!(forked.session_file_path.is_file(), "the rollout is written");
        assert_eq!(
            forked.launch_config.to_cli_args().unwrap()[..2],
            ["resume".to_string(), thread_id.to_string()]
        );
        // The launcher carries the rollout into the CODEX_HOME Codex runs with
        // (`ah_agents::resumed_session`); the launch names none of its own.
        assert!(
            forked.launch_config.env_vars.is_empty(),
            "{:?}",
            forked.launch_config.env_vars
        );
        let recorded = writer.generate_metadata.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].cwd, workspace.exec_path);
        // A fork is a new thread: never the recorded session's ID, which in
        // a CODEX_HOME shared with the parent names the parent's rollout.
        assert_ne!(recorded[0].session_id, timeline.session.session_id);
        uuid::Uuid::parse_str(&recorded[0].session_id).expect("a fresh thread UUID");

        // Even when the recorded session is itself a Codex thread. The mock
        // writer reports the same thread ID again (the Codex writer never
        // mints one twice), so this fork is branched into a workspace of its
        // own: in the first one its rollout's path is taken, and a fork is
        // never written over an existing session file.
        let second_dir = tempfile::tempdir().expect("tempdir");
        let mut forker =
            SessionForker::new(Arc::new(MockSnapshotProvider::new(PreparedWorkspace {
                exec_path: second_dir.path().to_path_buf(),
                cleanup_token: "codex-fork-cleanup-2".to_string(),
                ..workspace.clone()
            })));
        forker.register_writer(AgentType::Codex, writer.clone());
        let mut codex_timeline = create_test_timeline();
        codex_timeline.session.session_id = "0199f0a0-4444-7222-8333-444455556666".to_string();
        forker
            .fork_session(
                &create_test_snapshot(),
                &codex_timeline,
                2,
                "Continue",
                AgentType::Codex,
            )
            .await
            .expect("Codex restore of a Codex thread");
        let recorded = writer.generate_metadata.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert_ne!(recorded[1].session_id, codex_timeline.session.session_id);
        uuid::Uuid::parse_str(&recorded[1].session_id).expect("a fresh thread UUID");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_launch_config_prefers_resume_identifier_over_path() {
        let config = AgentLaunchConfig::new_for_fork(
            AgentType::Grok,
            PathBuf::from("/workspace"),
            PathBuf::from("/workspace/.grok/sessions/%2Fworkspace/session-id/chat_history.jsonl"),
        )
        .with_resume_identifier("019f171f-0030-7b31-a0af-f54f704f7c2a")
        .with_env_var("GROK_HOME", "/workspace/.grok");

        let args = config.to_cli_args().unwrap();
        let resume_pos = args.iter().position(|arg| arg == "--resume").expect("--resume");
        assert_eq!(
            args.get(resume_pos + 1).map(String::as_str),
            Some("019f171f-0030-7b31-a0af-f54f704f7c2a")
        );
        assert!(
            !args.iter().any(|arg| arg.ends_with("chat_history.jsonl")),
            "Grok --resume must use the UUID, not the session file path: {args:?}"
        );

        let missing_identifier = AgentLaunchConfig::new_for_fork(
            AgentType::Grok,
            PathBuf::from("/workspace"),
            PathBuf::from("/workspace/.grok/sessions/%2Fworkspace/session-id/chat_history.jsonl"),
        )
        .to_cli_args();
        assert!(
            matches!(
                missing_identifier,
                Err(ResumeArgsError::MissingNativeId { .. })
            ),
            "Grok launch args must never fall back to a chat_history path: {missing_identifier:?}"
        );
    }

    /// EP10: an in-place reconstruction restores no snapshot, writes the
    /// session under the parent's agent home with a fresh ID, and launches in
    /// the parent's working directory. The mock provider is the observer of
    /// "no snapshot was restored"; the mock writer stands in for a real
    /// per-agent writer, which `e2e_agent_fork_reconstructed_in_parent_directory`
    /// exercises against a real Claude Code binary.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_fork_session_in_place_restores_no_snapshot() {
        let mut log = TestLog::new("test_fork_session_in_place_restores_no_snapshot");
        let root = tempfile::tempdir().expect("tempdir");
        let working_dir = root.path().join("parent-work");
        let agent_home = root.path().join("parent-home");
        std::fs::create_dir_all(&working_dir).expect("work dir");
        let provider = Arc::new(MockSnapshotProvider::new(create_test_workspace()));
        let mut forker = SessionForker::new(provider.clone());
        forker.register_writer(
            AgentType::ClaudeCode,
            Arc::new(MockSessionWriter::new(AgentType::ClaudeCode)),
        );
        let timeline = create_test_timeline();
        let target = InPlaceForkTarget {
            working_dir: working_dir.clone(),
            agent_home: agent_home.clone(),
        };

        let fork = forker
            .fork_session_in_place(
                &timeline,
                timeline.len(),
                &["FORK-QUESTION".to_string()],
                AgentType::ClaudeCode,
                &target,
            )
            .expect("in-place fork");
        writeln!(log.file, "fork={fork:#?}").expect("write log");

        assert!(
            provider.get_branch_calls().is_empty(),
            "no snapshot is restored"
        );
        assert_ne!(fork.fork_session_id, timeline.session.session_id);
        assert_eq!(fork.working_dir, working_dir);
        assert_eq!(fork.launch_config.workspace_path, working_dir);
        assert_eq!(
            fork.session_file_path,
            crate::agent_paths::claude_project_session_path(
                &agent_home,
                &working_dir,
                &fork.fork_session_id
            )
        );
        assert!(fork.session_file_path.exists());
        let args = fork.launch_config.to_cli_args().unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--resume" && pair[1] == fork.fork_session_id),
            "Claude resumes the fork by its ID: {args:?}"
        );
        // Nothing was written into the parent's working directory.
        assert_eq!(
            std::fs::read_dir(&working_dir).expect("read work dir").count(),
            0
        );

        // A shared-database agent is refused rather than overwritten.
        forker.register_writer(
            AgentType::Goose,
            Arc::new(MockSessionWriter::new(AgentType::Goose)),
        );
        let refused = forker
            .fork_session_in_place(&timeline, 1, &[], AgentType::Goose, &target)
            .expect_err("goose keeps every session in one database");
        assert!(
            matches!(refused, ForkError::InPlaceUnsupported { .. }),
            "{refused}"
        );
        // Codex is refused too, even with a writer registered: it forks
        // natively, and fork selection must never pick reconstruction for it.
        forker.register_writer(
            AgentType::Codex,
            Arc::new(MockSessionWriter::new(AgentType::Codex)),
        );
        let refused = forker
            .fork_session_in_place(&timeline, 1, &[], AgentType::Codex, &target)
            .expect_err("Codex forks natively");
        assert!(
            matches!(refused, ForkError::InPlaceUnsupported { .. }),
            "{refused}"
        );
        for agent in [AgentType::ClaudeCode, AgentType::Gemini, AgentType::Qwen] {
            assert_eq!(in_place_fork_unsupported_reason(&agent), None, "{agent:?}");
        }
        for agent in [
            AgentType::Codex,
            AgentType::Goose,
            AgentType::OpenCode,
            AgentType::Copilot,
        ] {
            assert!(
                in_place_fork_unsupported_reason(&agent).is_some(),
                "{agent:?}"
            );
        }
        let relative = forker
            .fork_session_in_place(
                &timeline,
                1,
                &[],
                AgentType::ClaudeCode,
                &InPlaceForkTarget {
                    working_dir: PathBuf::from("relative"),
                    agent_home: agent_home.clone(),
                },
            )
            .expect_err("relative paths are refused");
        assert!(
            matches!(relative, ForkError::RelativeInPlacePath(_)),
            "{relative}"
        );
    }

    /// A workspace in a fresh temporary directory, for the tests that assert
    /// what a fork leaves on disk.
    fn temp_workspace(dir: &tempfile::TempDir, cleanup_token: &str) -> PreparedWorkspace {
        PreparedWorkspace {
            exec_path: dir.path().to_path_buf(),
            working_copy: WorkingCopyMode::CowOverlay,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: cleanup_token.to_string(),
        }
    }

    /// An in-place fork target in a fresh temporary directory: the parent's
    /// working directory (created) and its agent home (not created).
    fn in_place_target(root: &tempfile::TempDir) -> InPlaceForkTarget {
        let working_dir = root.path().join("parent-work");
        std::fs::create_dir_all(&working_dir).expect("create the parent's working directory");
        InPlaceForkTarget {
            working_dir,
            agent_home: root.path().join("parent-home"),
        }
    }

    /// A writer of Claude Code's entry shape, for the identity tests: one
    /// JSONL entry per event and per injected turn, each naming the
    /// `sessionId` and `cwd` of the session it belongs to. Its injection
    /// without an identity is `ClaudeCodeSessionWriter::inject_message`'s:
    /// the last entry's identity, else a fresh UUID and `"."`
    /// (`crates/ah-agents/src/claude_code/session_writer.rs`); with one
    /// (`inject_message_for`) the turn names the session it is given, as
    /// that writer's does.
    struct EntryIdentityWriter;

    impl EntryIdentityWriter {
        fn append(
            content: &mut SessionFileContent,
            role: &str,
            text: &str,
            session_id: &str,
            cwd: &str,
        ) {
            let entry = json!({"type": role, "text": text, "sessionId": session_id, "cwd": cwd});
            content.bytes.extend_from_slice(entry.to_string().as_bytes());
            content.bytes.push(b'\n');
            content.checksum = SessionFileContent::compute_checksum(&content.bytes);
        }

        fn entries(bytes: &[u8]) -> Vec<serde_json::Value> {
            String::from_utf8_lossy(bytes)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| serde_json::from_str(line).expect("a JSON entry"))
                .collect()
        }

        /// The entry of the turn `text`.
        fn turn(bytes: &[u8], text: &str) -> Option<serde_json::Value> {
            Self::entries(bytes).into_iter().find(|entry| entry["text"] == text)
        }
    }

    impl AgentSessionWriter for EntryIdentityWriter {
        fn agent_type(&self) -> AgentType {
            AgentType::ClaudeCode
        }

        fn generate_session_file(
            &self,
            _timeline: &ObservedEventTimeline,
            up_to_event_index: usize,
            session_metadata: &SessionMetadata,
        ) -> crate::Result<SessionFileContent> {
            let mut content =
                SessionFileContent::with_auto_checksum(Vec::new(), "application/x-jsonlines");
            let cwd = session_metadata.cwd.to_string_lossy();
            for index in 0..up_to_event_index {
                Self::append(
                    &mut content,
                    "assistant",
                    &format!("event {index}"),
                    &session_metadata.session_id,
                    &cwd,
                );
            }
            Ok(content)
        }

        fn trim_session_file(
            &self,
            _original_path: &Path,
            _up_to_event_index: usize,
            _timeline: &ObservedEventTimeline,
        ) -> crate::Result<SessionFileContent> {
            Err(crate::Error::generic("the identity tests trim nothing"))
        }

        fn inject_message(
            &self,
            session_content: &mut SessionFileContent,
            message: &str,
        ) -> crate::Result<()> {
            let (session_id, cwd) = match Self::entries(&session_content.bytes).last() {
                Some(last) => (
                    last["sessionId"].as_str().unwrap_or_default().to_string(),
                    last["cwd"].as_str().unwrap_or_default().to_string(),
                ),
                None => (Uuid::new_v4().to_string(), ".".to_string()),
            };
            Self::append(session_content, "user", message, &session_id, &cwd);
            Ok(())
        }

        fn inject_message_for(
            &self,
            session_content: &mut SessionFileContent,
            message: &str,
            session: SessionFileIdentity<'_>,
        ) -> crate::Result<()> {
            Self::append(
                session_content,
                "user",
                message,
                session.session_id,
                &session.cwd.to_string_lossy(),
            );
            Ok(())
        }

        fn file_extension(&self) -> &'static str {
            "jsonl"
        }

        fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
            PathBuf::from(".claude/projects")
        }
    }

    /// Issue `2026-12-10-an-antigravity-snapshot-fork-is-written-under-the-parents-conversation-id`:
    /// an AntiGravity fork from a snapshot is a new conversation, written
    /// under a fresh conversation ID that everything the writer emits names
    /// (`Session-Forking-Implementation-Details.md`, § Complete Fork
    /// Operation, steps 3-4), so the parent's transcript, which the branch
    /// holds at the parent's ID, is left exactly as it was.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_antigravity_snapshot_fork_is_a_new_conversation_beside_the_parents() {
        let mut log =
            TestLog::new("an_antigravity_snapshot_fork_is_a_new_conversation_beside_the_parents");
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = temp_workspace(&dir, "agy-fork-identity");
        let mut forker = SessionForker::new(Arc::new(MockSnapshotProvider::new(workspace.clone())));
        let writer = Arc::new(MockSessionWriter::new(AgentType::AntiGravity));
        forker.register_writer(AgentType::AntiGravity, writer.clone());
        let parent_id = "6b0f8a52-3c1e-4d2a-9b7e-2f1d3c4b5a69";
        let mut timeline = create_test_timeline();
        timeline.session.session_id = parent_id.to_string();
        let brain = workspace.exec_path.join(".gemini").join("antigravity-cli").join("brain");
        let transcript_of = |conversation: &str| {
            brain
                .join(conversation)
                .join(".system_generated")
                .join("logs")
                .join(ANTIGRAVITY_FORK_TRANSCRIPT_FILE_NAME)
        };
        let parents_transcript = transcript_of(parent_id);
        std::fs::create_dir_all(parents_transcript.parent().expect("logs directory"))
            .expect("create the parent's logs directory");
        let parents_bytes = b"{\"step_index\":0,\"content\":\"the parent's own transcript\"}\n";
        std::fs::write(&parents_transcript, parents_bytes).expect("write the parent's transcript");

        let forked = forker
            .fork_session_with_messages(
                &create_test_snapshot(),
                &timeline,
                2,
                &["Try another approach".to_string()],
                AgentType::AntiGravity,
            )
            .await
            .expect("AntiGravity fork");
        let conversation = forked
            .session_file_path
            .strip_prefix(&brain)
            .ok()
            .and_then(|rest| rest.components().next())
            .map(|component| component.as_os_str().to_string_lossy().into_owned());
        let recorded = writer.generate_metadata.lock().unwrap().clone();
        writeln!(
            log.file,
            "path={} conversation={conversation:?} recorded={recorded:?}",
            forked.session_file_path.display()
        )
        .expect("write test log");

        let conversation = conversation.expect("the fork is written in agy's brain layout");
        assert_ne!(
            conversation, parent_id,
            "the fork is a new conversation, never the parent's"
        );
        assert_eq!(forked.session_file_path, transcript_of(&conversation));
        assert!(
            forked.session_file_path.is_file(),
            "the fork's transcript is written"
        );
        assert_eq!(
            std::fs::read(&parents_transcript).expect("read the parent's transcript"),
            parents_bytes,
            "the parent's transcript is untouched, byte for byte"
        );
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].session_id, conversation,
            "the writer is given the fork's conversation ID"
        );
        assert_eq!(recorded[0].cwd, workspace.exec_path);
    }

    /// A fork from a snapshot writes a new session file: a file already at
    /// its path is an error, and is left as it was, never written over
    /// (§ Complete Fork Operation, step 4). The mock writer reports one fixed
    /// thread ID, which the Codex writer never mints twice, so the path of
    /// the fork's rollout is known before it runs.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_snapshot_fork_never_writes_over_an_existing_session_file() {
        let mut log = TestLog::new("a_snapshot_fork_never_writes_over_an_existing_session_file");
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = temp_workspace(&dir, "codex-fork-existing");
        let mut forker = SessionForker::new(Arc::new(MockSnapshotProvider::new(workspace.clone())));
        let thread_id = "0199f0a0-5555-7222-8333-444455556666";
        forker.register_writer(
            AgentType::Codex,
            Arc::new(MockSessionWriter::new(AgentType::Codex).with_native_session_id(thread_id)),
        );
        let timeline = create_test_timeline();
        let existing = workspace.exec_path.join(".codex").join(
            crate::agent_paths::codex_rollout_relative_path(thread_id, timeline.session.started_at),
        );
        std::fs::create_dir_all(existing.parent().expect("rollout directory"))
            .expect("create the rollout directory");
        let existing_bytes = b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"another\"}}\n";
        std::fs::write(&existing, existing_bytes).expect("write the existing rollout");

        let result = forker
            .fork_session(
                &create_test_snapshot(),
                &timeline,
                2,
                "Continue",
                AgentType::Codex,
            )
            .await;
        writeln!(
            log.file,
            "existing={} result={result:?}",
            existing.display()
        )
        .expect("write test log");

        let error = result.expect_err("a fork never writes over an existing session file");
        assert!(
            matches!(&error, ForkError::Io(io) if io.kind() == ErrorKind::AlreadyExists),
            "{error}"
        );
        assert_eq!(
            std::fs::read(&existing).expect("read the existing rollout"),
            existing_bytes,
            "the existing file is untouched, byte for byte"
        );
    }

    /// Issue `2026-12-10-the-forking-spec-appends-every-injected-message-as-a-user-turn-time-travel-makes-the-last-the-prompt`:
    /// an in-place fork delivers its queued turn as the prompt the resumed
    /// agent is launched with, as a fork from a snapshot does, and leaves it
    /// out of the session file, where a resumed agent would not act on it
    /// (`specs/Agent-Time-Travel.md`).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_in_place_fork_launches_with_its_queued_turn_as_the_prompt() {
        let mut log = TestLog::new("an_in_place_fork_launches_with_its_queued_turn_as_the_prompt");
        let root = tempfile::tempdir().expect("tempdir");
        let target = in_place_target(&root);
        let mut forker =
            SessionForker::new(Arc::new(MockSnapshotProvider::new(create_test_workspace())));
        let writer = Arc::new(MockSessionWriter::new(AgentType::ClaudeCode));
        forker.register_writer(AgentType::ClaudeCode, writer.clone());
        let timeline = create_test_timeline();

        let fork = forker
            .fork_session_in_place(
                &timeline,
                timeline.len(),
                &["FORK-QUESTION".to_string()],
                AgentType::ClaudeCode,
                &target,
            )
            .expect("in-place fork");
        let written =
            std::fs::read_to_string(&fork.session_file_path).expect("read the fork's file");
        writeln!(
            log.file,
            "inject_calls={:?}\nlaunch_config={:?}\nwritten={written}",
            writer.get_inject_calls(),
            fork.launch_config
        )
        .expect("write test log");

        assert_eq!(
            fork.launch_config.pending_turn.as_deref(),
            Some("FORK-QUESTION")
        );
        assert_eq!(
            fork.launch_config.launch_prompt().as_deref(),
            Some("FORK-QUESTION")
        );
        assert!(
            writer.get_inject_calls().is_empty(),
            "the pending turn is not injected"
        );
        assert!(
            !written.contains("FORK-QUESTION"),
            "the file has no trailing user turn: {written}"
        );
        assert!(fork.launch_config.resume_mode, "the fork is resumed");
    }

    /// With several queued turns, an in-place fork injects every turn but the
    /// last into the session file, in order, and the last is the prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_in_place_fork_injects_every_queued_turn_but_the_last() {
        let mut log = TestLog::new("an_in_place_fork_injects_every_queued_turn_but_the_last");
        let root = tempfile::tempdir().expect("tempdir");
        let target = in_place_target(&root);
        let mut forker =
            SessionForker::new(Arc::new(MockSnapshotProvider::new(create_test_workspace())));
        let writer = Arc::new(MockSessionWriter::new(AgentType::ClaudeCode));
        forker.register_writer(AgentType::ClaudeCode, writer.clone());
        let timeline = create_test_timeline();
        let queued = vec![
            "first queued turn".to_string(),
            "second queued turn".to_string(),
            "third queued turn".to_string(),
        ];

        let fork = forker
            .fork_session_in_place(
                &timeline,
                timeline.len(),
                &queued,
                AgentType::ClaudeCode,
                &target,
            )
            .expect("in-place fork");
        let written =
            std::fs::read_to_string(&fork.session_file_path).expect("read the fork's file");
        let inject_calls = writer.get_inject_calls();
        writeln!(
            log.file,
            "inject_calls={inject_calls:?}\nlaunch_config={:?}\nwritten={written}",
            fork.launch_config
        )
        .expect("write test log");

        assert_eq!(
            inject_calls,
            queued[..2],
            "every queued turn but the last is injected once, in order"
        );
        let first = written.find("first queued turn").expect("first turn in the file");
        let second = written.find("second queued turn").expect("second turn in the file");
        assert!(first < second, "the file keeps the queue's order");
        assert!(
            !written.contains("third queued turn"),
            "the last turn is the prompt, not a turn in the file: {written}"
        );
        assert_eq!(
            fork.launch_config.pending_turn.as_deref(),
            Some("third queued turn")
        );
        assert!(fork.launch_config.resume_mode);
    }

    /// An in-place fork before the first event with a single queued turn has
    /// no conversation to resume, so, as a fork from a snapshot, it is
    /// launched fresh with that turn as its prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_in_place_fork_before_the_first_event_with_one_turn_launches_fresh() {
        let mut log =
            TestLog::new("an_in_place_fork_before_the_first_event_with_one_turn_launches_fresh");
        let root = tempfile::tempdir().expect("tempdir");
        let target = in_place_target(&root);
        let mut forker =
            SessionForker::new(Arc::new(MockSnapshotProvider::new(create_test_workspace())));
        let writer = Arc::new(MockSessionWriter::new(AgentType::ClaudeCode));
        forker.register_writer(AgentType::ClaudeCode, writer.clone());

        let fork = forker
            .fork_session_in_place(
                &create_test_timeline(),
                0,
                &["hi".to_string()],
                AgentType::ClaudeCode,
                &target,
            )
            .expect("in-place fork");
        writeln!(
            log.file,
            "inject_calls={:?}\nlaunch_config={:?}",
            writer.get_inject_calls(),
            fork.launch_config
        )
        .expect("write test log");

        assert_eq!(fork.launch_config.pending_turn.as_deref(), Some("hi"));
        assert_eq!(fork.launch_config.launch_prompt().as_deref(), Some("hi"));
        assert!(writer.get_inject_calls().is_empty());
        assert!(
            !fork.launch_config.resume_mode,
            "an empty transcript is not resumable, so the agent is launched fresh"
        );
    }

    /// Issue `2026-12-10-claude-inject-message-on-an-empty-prefix-names-a-random-session-and-cwd-dot`:
    /// a turn a fork injects names the fork's own session ID and working
    /// directory (§ Complete Fork Operation, step 3), even when the fork is
    /// cut before the first event and the turn has no entry before it to
    /// take them from. The fork has two queued turns, so the earlier one is
    /// written into the file and the later one is the prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_fork_at_the_first_event_names_itself_in_the_turn_it_injects() {
        let mut log = TestLog::new("a_fork_at_the_first_event_names_itself_in_the_turn_it_injects");
        let root = tempfile::tempdir().expect("tempdir");
        let target = in_place_target(&root);
        let branch = tempfile::tempdir().expect("tempdir");
        let workspace = temp_workspace(&branch, "claude-fork-identity");
        let mut forker = SessionForker::new(Arc::new(MockSnapshotProvider::new(workspace.clone())));
        forker.register_writer(AgentType::ClaudeCode, Arc::new(EntryIdentityWriter));
        let timeline = create_test_timeline();
        let queued = ["hi".to_string(), "next".to_string()];

        // In place, in the parent's working directory.
        let fork = forker
            .fork_session_in_place(&timeline, 0, &queued, AgentType::ClaudeCode, &target)
            .expect("in-place fork");
        let written = std::fs::read(&fork.session_file_path).expect("read the fork's file");
        writeln!(
            log.file,
            "in place: fork_session_id={} written={}",
            fork.fork_session_id,
            String::from_utf8_lossy(&written)
        )
        .expect("write test log");
        let turn = EntryIdentityWriter::turn(&written, "hi").expect("the earlier turn is written");
        assert_eq!(turn["sessionId"], fork.fork_session_id.as_str());
        assert_eq!(turn["cwd"], &*target.working_dir.to_string_lossy());

        // From a snapshot, in the branched workspace.
        let forked = forker
            .fork_session_with_messages(
                &create_test_snapshot(),
                &timeline,
                0,
                &queued,
                AgentType::ClaudeCode,
            )
            .await
            .expect("snapshot fork");
        let fork_session_id = forked
            .launch_config
            .resume_identifier
            .clone()
            .expect("Claude resumes by its ID");
        writeln!(
            log.file,
            "snapshot: fork_session_id={fork_session_id} written={}",
            String::from_utf8_lossy(&forked.session_content.bytes)
        )
        .expect("write test log");
        let turn = EntryIdentityWriter::turn(&forked.session_content.bytes, "hi")
            .expect("the earlier turn is written");
        assert_eq!(turn["sessionId"], fork_session_id.as_str());
        assert_eq!(turn["cwd"], &*workspace.exec_path.to_string_lossy());
    }

    /// Control for the test above: a fork cut after the first event already
    /// names itself in the turn it injects, as the entries before it do.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_fork_after_the_first_event_names_itself_in_the_turn_it_injects() {
        let mut log =
            TestLog::new("a_fork_after_the_first_event_names_itself_in_the_turn_it_injects");
        let branch = tempfile::tempdir().expect("tempdir");
        let workspace = temp_workspace(&branch, "claude-fork-identity-control");
        let mut forker = SessionForker::new(Arc::new(MockSnapshotProvider::new(workspace.clone())));
        forker.register_writer(AgentType::ClaudeCode, Arc::new(EntryIdentityWriter));

        let forked = forker
            .fork_session_with_messages(
                &create_test_snapshot(),
                &create_test_timeline(),
                2,
                &["hi".to_string(), "next".to_string()],
                AgentType::ClaudeCode,
            )
            .await
            .expect("snapshot fork");
        let fork_session_id = forked
            .launch_config
            .resume_identifier
            .clone()
            .expect("Claude resumes by its ID");
        writeln!(
            log.file,
            "fork_session_id={fork_session_id} written={}",
            String::from_utf8_lossy(&forked.session_content.bytes)
        )
        .expect("write test log");
        let turn = EntryIdentityWriter::turn(&forked.session_content.bytes, "hi")
            .expect("the earlier turn is written");
        assert_eq!(turn["sessionId"], fork_session_id.as_str());
        assert_eq!(turn["cwd"], &*workspace.exec_path.to_string_lossy());
        assert!(
            EntryIdentityWriter::turn(&forked.session_content.bytes, "next").is_none(),
            "the last turn is the prompt"
        );
    }
}

/// `RAR4`: a fork inherits its parent's account and cumulative history taint.
#[cfg(test)]
mod account_affinity_tests {
    use super::*;
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_credentials::config::{
        ConfiguredAccount, GovernedRepo, RepoLlmPolicyConfig, UpstreamLlmProvider,
    };
    use ah_local_db::{Database, SessionRecord, SessionStore, TenantContext};
    use std::collections::BTreeSet;

    /// A workspace member with its trusted `[repositories.<id>.llm-policy]`.
    fn member(id: &str, allowed_accounts: Option<&[&str]>) -> GovernedRepo {
        let repo = GovernedRepo::new(id)
            .with_remote(format!("https://github.com/example/{id}.git"))
            .with_path(format!("/workspace/{id}"));
        match allowed_accounts {
            None => repo,
            Some(accounts) => repo.with_layer(
                ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
                RepoLlmPolicyConfig {
                    allowed_accounts: Some(accounts.iter().map(|a| a.to_string()).collect()),
                    ..RepoLlmPolicyConfig::default()
                },
            ),
        }
    }

    /// The workspace: a corporate repository (corp accounts only), a shared
    /// unconstrained one, and a personal one (personal account only), with the
    /// given members parked.
    fn workspace(parked: &[&str]) -> RepoLlmPolicyInputs {
        RepoLlmPolicyInputs {
            workspace_repositories: vec![
                member(
                    "repo-company-a",
                    Some(&["corp-account-a", "corp-account-b"]),
                ),
                member("repo-shared", None),
                member("repo-personal", Some(&["personal-account"])),
            ],
            parked: parked.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>(),
            configured_accounts: ["corp-account-a", "corp-account-b", "personal-account"]
                .iter()
                .map(|name| {
                    ConfiguredAccount::new("claude", *name, Some(UpstreamLlmProvider::Anthropic))
                })
                .collect(),
            ..RepoLlmPolicyInputs::default()
        }
    }

    /// A Claude account with `remaining` of 100 requests left this week, its
    /// usage seeded into `limits` as the weekly and rolling 5-hour windows
    /// (one merged snapshot fed both before the account limits store, AL9).
    fn claude_account(
        name: &str,
        remaining: u64,
        limits: &mut ah_credentials::InMemoryLimitSnapshots,
    ) -> ah_credentials::Account {
        let account =
            ah_credentials::Account::new(name.to_string(), ah_credentials::AgentSoftware::Claude);
        let reading = ah_credentials::RateLimitInfo {
            requests_used: Some(100 - remaining),
            requests_limit: Some(100),
            requests_remaining: Some(remaining),
            reset_at: Some(Utc::now() + chrono::Duration::hours(2)),
            window_seconds: Some(7 * 24 * 60 * 60),
            observed_at: Utc::now(),
            usage_percent: Some(u8::try_from(100 - remaining).unwrap_or(100)),
            available_resets: 0,
            reset_expiries: Vec::new(),
        };
        for kind in [
            ah_credentials::account_limits::WindowKind::Weekly,
            ah_credentials::account_limits::WindowKind::Rolling5h,
        ] {
            limits.insert(account.agent, name, kind, "", reading.clone());
        }
        account
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_fork_inherits_associated_account_and_enforces_history_exposed_repo_taint()
    {
        // --- The parent: launched over repo-company-a + repo-shared, bound to
        // corp-account-a, persisted in the real session store. -------------
        let mut parent_inputs = workspace(&["repo-personal"]);
        parent_inputs.requested_account = Some("corp-account-a".to_string());
        let parent_policy = resolve_session_llm_policy(&parent_inputs, None, Some("claude"))
            .expect("parent policy");
        let mut parent_affinity = SessionAccountAffinity {
            effective_allowed_providers: parent_policy
                .policy
                .providers_restricted
                .then(|| parent_policy.policy.allowed_providers.clone()),
            effective_allowed_accounts: Some(parent_policy.policy.allowed_accounts.clone()),
            history_exposed_repositories: parent_policy.history_exposed_repositories.clone(),
            ..Default::default()
        };
        parent_affinity.bind(
            parent_policy.associated_account.clone().expect("bound"),
            Some("anthropic".to_string()),
            AccountLineageReason::Initial,
            1_000,
        );
        let db = Database::open_in_memory().await.expect("sqlite");
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);
        let mut parent_row = SessionRecord::new("parent", "running", "2026-10-16T08:00:00Z");
        parent_row.set_account_affinity(parent_affinity);
        store.insert(&parent_row).await.expect("insert parent");
        let parent = store.get("parent").await.expect("get").expect("parent row");
        assert_eq!(parent.associated_account.as_deref(), Some("corp-account-a"));
        assert!(parent.history_exposed_repositories.contains(&"repo-company-a".to_string()));

        // Non-vacuity: corp-account-b has far more unused quota, so stateless
        // selection would move the child off the parent's warm cache.
        let mut limits = ah_credentials::InMemoryLimitSnapshots::new();
        let accounts = [
            claude_account("corp-account-a", 5, &mut limits),
            claude_account("corp-account-b", 95, &mut limits),
        ];
        let unconstrained = ah_credentials::select_assignments(
            &ah_credentials::candidates_with_live_counts(
                &accounts,
                &ah_credentials::LiveSessionCounts::new(),
                &limits,
            ),
            1,
            &ah_credentials::PolicyWeights::default(),
            &ah_credentials::RotationState::default(),
            &ah_credentials::AgentSoftware::Claude,
            Utc::now(),
        );
        assert_eq!(unconstrained[0].account_name, "corp-account-b");

        // --- (1)+(2) The fork: repo-company-a was parked before the fork, so
        // the child's own view has only repo-shared remaining. -------------
        let child_view = workspace(&["repo-company-a", "repo-personal"]);
        // Without the inherited taint, that view would permit the personal
        // account (repo-shared restricts nothing).
        let untainted =
            resolve_session_llm_policy(&child_view, None, Some("claude")).expect("untainted");
        assert!(untainted.policy.permits_token("personal-account"));

        let request = ForkAccountAffinityRequest {
            parent: parent.account_affinity(),
            child: Some(ForkChildPolicy {
                inputs: child_view.clone(),
                grant: None,
                agent: Some("claude".to_string()),
            }),
            unavailable_accounts: Vec::new(),
            at_ms: 5_000,
        };
        let forked_child = resolve_fork_account_affinity(&request).expect("fork admitted");
        assert_eq!(
            forked_child.associated_account.as_deref(),
            Some("corp-account-a")
        );
        assert_eq!(forked_child.account_lineage.len(), 1);
        assert_eq!(
            forked_child.account_lineage[0].reason,
            AccountLineageReason::ForkInherited
        );
        assert!(
            forked_child
                .history_exposed_repositories
                .contains(&"repo-company-a".to_string())
        );
        assert!(forked_child.history_exposed_repositories.contains(&"repo-shared".to_string()));
        // The child can never switch to the account repo-company-a forbids.
        assert_eq!(
            forked_child.effective_allowed_accounts,
            Some(vec![
                "corp-account-a".to_string(),
                "corp-account-b".to_string()
            ])
        );
        assert!(!forked_child.permits("personal-account", Some("anthropic")));

        // The inherited account is the parent's own, not whichever permitted
        // account ranks first: a parent bound to corp-account-b forks onto
        // corp-account-b.
        let mut parent_on_b = parent.account_affinity();
        parent_on_b.switch_to(
            "corp-account-b",
            None,
            AccountLineageReason::RateLimit,
            2_000,
        );
        let child_of_b = resolve_fork_account_affinity(&ForkAccountAffinityRequest {
            parent: parent_on_b,
            child: request.child.clone(),
            unavailable_accounts: Vec::new(),
            at_ms: 5_500,
        })
        .expect("fork admitted");
        assert_eq!(
            child_of_b.associated_account.as_deref(),
            Some("corp-account-b")
        );

        // The child's binding is durable on its own row.
        let mut child_row = SessionRecord::new("child", "queued", "2026-10-16T08:05:00Z");
        child_row.forked_from_session_id = Some("parent".to_string());
        store.insert(&child_row).await.expect("insert child");
        assert!(store.record_account_affinity("child", &forked_child).await.expect("persist"));
        let child = store.get("child").await.expect("get").expect("child row");
        assert_eq!(child.associated_account.as_deref(), Some("corp-account-a"));
        assert!(child.history_exposed_repositories.contains(&"repo-company-a".to_string()));

        // A fork over the parent's own repositories (timeline branch, `--btw`
        // in place) inherits the persisted affinity verbatim, and an
        // unavailable (AuthFailed / deleted) parent account is not inherited.
        let same_view = resolve_fork_account_affinity(&ForkAccountAffinityRequest {
            parent: parent.account_affinity(),
            at_ms: 6_000,
            ..ForkAccountAffinityRequest::default()
        })
        .expect("same-view fork");
        assert_eq!(
            same_view.associated_account.as_deref(),
            Some("corp-account-a")
        );
        assert_eq!(
            same_view.history_exposed_repositories,
            parent.history_exposed_repositories
        );
        let failed_parent_account = resolve_fork_account_affinity(&ForkAccountAffinityRequest {
            parent: parent.account_affinity(),
            child: request.child.clone(),
            unavailable_accounts: vec!["corp-account-a".to_string()],
            at_ms: 7_000,
        })
        .expect("permitted alternate");
        assert_eq!(
            failed_parent_account.associated_account.as_deref(),
            Some("corp-account-b")
        );

        // --- Negative control: seeding the parent's transcript into
        // repo-personal (which requires personal-account) is disjoint from the
        // parent's history and fails closed, before any session file exists.
        let personal_view = workspace(&["repo-company-a", "repo-shared"]);
        let refused = resolve_fork_account_affinity(&ForkAccountAffinityRequest {
            parent: parent.account_affinity(),
            child: Some(ForkChildPolicy {
                inputs: personal_view.clone(),
                grant: None,
                agent: Some("claude".to_string()),
            }),
            unavailable_accounts: Vec::new(),
            at_ms: 8_000,
        })
        .expect_err("transcript must not reach personal-account");
        assert!(
            matches!(
                refused,
                ForkError::RepositoryLlmPolicy(ContractError::DisjointRepositoryLlmPolicy(_))
            ),
            "{refused:?}"
        );
        // The same repository view in a fresh session (no inherited
        // transcript) is admitted on the personal account.
        let fresh =
            resolve_session_llm_policy(&personal_view, None, Some("claude")).expect("fresh");
        assert_eq!(
            fresh.associated_account.as_deref(),
            Some("personal-account")
        );
    }

    /// SDS7: a fork with its own repository view keeps its parent's data-source
    /// governing set. The parent (bound to corp-account-a, its repositories
    /// permitting corp-account-b too) read a source allowed only for
    /// corp-account-a; the child's view restricts nothing on its own, yet the
    /// child is permitted only corp-account-a and carries the source.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_fork_with_its_own_view_inherits_the_data_source_governing_set() {
        let mut parent = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec![
                "corp-account-a".to_string(),
                "corp-account-b".to_string(),
            ]),
            history_exposed_repositories: vec!["repo-company-a".to_string()],
            ..Default::default()
        };
        parent.bind(
            "corp-account-a",
            Some("anthropic".to_string()),
            AccountLineageReason::Initial,
            1_000,
        );
        let source = ah_domain_types::DataSourceGovernance {
            source: "llm-chat-history".to_string(),
            allowed_providers: None,
            allowed_accounts: Some(vec!["claude:corp-account-a".to_string()]),
        };
        parent.govern_data_source(source.clone()).expect("the parent may read it");
        let request = |parent: SessionAccountAffinity| ForkAccountAffinityRequest {
            parent,
            child: Some(ForkChildPolicy {
                inputs: workspace(&["repo-company-a", "repo-personal"]),
                grant: None,
                agent: Some("claude".to_string()),
            }),
            unavailable_accounts: Vec::new(),
            at_ms: 5_000,
        };
        let child = resolve_fork_account_affinity(&request(parent.clone())).expect("admitted");
        assert_eq!(child.governing_data_sources, vec![source]);
        assert_eq!(child.associated_account.as_deref(), Some("corp-account-a"));
        assert_eq!(
            child.effective_allowed_accounts,
            Some(vec!["corp-account-a".to_string()])
        );
        assert!(!child.permits("corp-account-b", Some("anthropic")));

        // Negative control: without the read the child may also use
        // corp-account-b.
        let mut unread = parent;
        unread.governing_data_sources.clear();
        let child = resolve_fork_account_affinity(&request(unread)).expect("admitted");
        assert!(child.permits("corp-account-b", Some("anthropic")));
    }
}
