// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loop-mode E2E harness: drive an `ah` loop through the real binary, against
//! the REAL agent CLI, with only the LLM PROVIDER mocked.
//!
//! The seam is the provider, and nothing above it. Each test starts Agent
//! Harbor's own `llm-api-proxy test-server` loaded with a scenario file, pins
//! every agent CLI at it through the agent's own base-URL variable — the same
//! variable a deployment's proxy uses — and then runs the real `ah` binary.
//! What that exercises is the real agent binary, its real argv contract, its
//! real session files and the real launcher; the only thing simulated is what
//! the provider answers.
//!
//! The prior harness scripted the AGENT instead (a shim binary installed under
//! each agent's name, and pinned into the per-agent `AH_*_BINARY` overrides).
//! That sits above the seam: nothing real about the agent ran, and because
//! every agent name was a copy of one shim, the per-agent matrix had one
//! agent's worth of coverage. It is gone.

use ah_process_output::ReliableOutput;
pub mod proxy;

use ah_server::pidfile::{DaemonPidFile, read_pid_file};
use ah_server::test_support::TestDaemonEnvironment;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The agent CLIs `ah ask --only-agents` knows how to invoke.
///
/// This is the list in `parallel_query::agent_cli_invocation`. A loop must
/// behave identically whichever of these answers, so every loop mode runs
/// against all of them — and now really does, because each case launches that
/// agent's own binary rather than a shared stand-in.
pub const SUPPORTED_AGENTS: &[&str] = &["claude", "codex", "copilot", "gemini", "amp"];

/// The stand-in credential every agent is handed.
///
/// Not a secret and not a redaction of one. The mocked provider authenticates
/// nobody, but an agent CLI refuses to start without *some* key — and, just as
/// important, a placeholder OVERRIDES whatever real key the developer has
/// exported, so an agent that ignored its base-URL override and dialled the
/// real endpoint anyway cannot authenticate there.
pub const PLACEHOLDER_LLM_API_KEY: &str = "ah-proxy-managed";

/// The model the mocked provider advertises, and the one every agent is told to
/// use.
///
/// `llm-api-proxy`'s default provider config serves exactly this id, and its
/// `/v1/models` listing and per-model retrieve route agree on it. It has to be
/// a real entry in that listing rather than any placeholder string: an agent
/// that validates its model against the endpoint (GitHub Copilot does) must get
/// a 200 for it, and the mock answers 404 for an id it does not serve — the
/// same way a provider would.
///
/// It is a MODEL and not a preference: Copilot in BYOK mode — which is what
/// routing it through a custom endpoint makes it — refuses to start at all
/// without one.
pub const MOCK_PROVIDER_MODEL: &str = "gpt-3.5-turbo";

/// The base URL `agent` must be given for a server rooted at `root`.
///
/// Not uniform, because the CLIs do not compose their paths the same way.
/// Claude, Gemini and Amp append their own version prefix
/// (`{base}/v1/messages`, `{base}/v1beta/models/…`), so they take the server's
/// root; Codex composes `{base}/responses` from a provider's configured
/// `base_url` and Copilot's BYOK provider composes `{base}/chat/completions`
/// and `{base}/models/{id}` from its own, so for those two the prefix has to be
/// part of the base URL they are handed. Giving every agent the same spelling
/// makes one of them POST to a path the server does not route.
///
/// Copilot is why this is worth stating twice. Handed a host-only URL it 404s
/// on every call and reports the 404 as `Model '<id>' not found on provider
/// (HTTP 404)` — an error about the model for a fault in the path — which is
/// how this was originally recorded as a missing per-model route on the mock
/// rather than as a base URL a segment short.
pub fn provider_base_url(agent: &str, root: &str) -> String {
    let root = root.trim_end_matches('/');
    match agent {
        "codex" | "copilot" => format!("{root}/v1"),
        _ => root.to_string(),
    }
}

/// Every environment variable that pins `agent` at `base_url`.
///
/// This is the production override an operator uses to route an agent through
/// a deployment's LLM proxy, kept in agreement with
/// `parallel_query::agent_llm_env` and `crates/ah-agents/src/<agent>.rs`. An
/// agent with NO entry here cannot be pinned, so the harness refuses to run it
/// rather than letting it fall through to a real provider.
pub fn provider_pinning_env(agent: &str, base_url: &str) -> Vec<(String, String)> {
    let endpoints: &[&str] = match agent {
        "claude" => &["ANTHROPIC_BASE_URL"],
        "codex" => &["OPENAI_BASE_URL", "OPENAI_API_BASE", "CODEX_API_BASE"],
        "copilot" => &["COPILOT_PROVIDER_BASE_URL"],
        "gemini" => &["GOOGLE_GEMINI_BASE_URL"],
        "amp" => &["AMP_URL"],
        _ => &[],
    };
    // EVERY credential the agent would accept, not just its primary one.
    //
    // The fence is "an agent that ignored its base-URL override cannot
    // authenticate against the real endpoint either", and that only holds if
    // the placeholder displaces every credential the CLI knows how to use.
    // Claude Code takes a subscription token from `ANTHROPIC_AUTH_TOKEN` or
    // `CLAUDE_CODE_OAUTH_TOKEN` (what `claude setup-token` exports) INSTEAD of
    // an API key, so overriding `ANTHROPIC_API_KEY` alone leaves a developer
    // with a subscription fully authenticated at the real endpoint; Gemini
    // takes `GOOGLE_API_KEY` as an alias for `GEMINI_API_KEY`. Overriding one
    // alias and leaving its siblings is the difference between a fence and the
    // appearance of one.
    let keys: &[&str] = match agent {
        "claude" => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ],
        "codex" => &["OPENAI_API_KEY", "CODEX_API_KEY"],
        // Copilot authenticates as GitHub and separately as a BYOK provider.
        "copilot" => &["GH_TOKEN", "GITHUB_TOKEN", "COPILOT_PROVIDER_API_KEY"],
        "gemini" => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        "amp" => &["AMP_API_KEY"],
        _ => &[],
    };

    // Everything else the CLI needs before it will speak to that endpoint at
    // all. Transcribed from the same two production mappings as the rest of
    // this function, and each entry is a REFUSAL TO START rather than a
    // preference:
    //   - Copilot in BYOK mode exits "BYOK providers require an explicit model"
    //     with no `COPILOT_MODEL`, and needs the provider's dialect named;
    //   - Gemini exits 55 "not running in a trusted directory" unless the
    //     workspace is trusted, which is otherwise an interactive decision.
    //
    // `COPILOT_AUTO_UPDATE` is the one entry that is NOT a refusal to start,
    // and it is here for the hermeticity fence rather than for the launch:
    // Copilot checks github.com for a newer build on every launch, which is
    // real outbound traffic from a run described as hermetic (it logs `GitHub
    // API rate limit exceeded` under a full matrix run). It reaches no provider
    // and spends no model quota, so it never failed a case — which is exactly
    // why it survived. Setting it costs nothing if the CLI ignores it and
    // removes a per-session network round trip if it does not. The separate
    // `gh` auth probe is NOT closed by this.
    let settings: &[(&str, &str)] = match agent {
        "copilot" => &[
            ("COPILOT_PROVIDER_TYPE", "openai"),
            ("COPILOT_MODEL", MOCK_PROVIDER_MODEL),
            ("COPILOT_AUTO_UPDATE", "false"),
        ],
        "gemini" => &[("GEMINI_CLI_TRUST_WORKSPACE", "true")],
        _ => &[],
    };

    endpoints
        .iter()
        .map(|name| (name.to_string(), base_url.to_string()))
        .chain(keys.iter().map(|name| (name.to_string(), PLACEHOLDER_LLM_API_KEY.to_string())))
        .chain(settings.iter().map(|(name, value)| (name.to_string(), value.to_string())))
        .collect()
}

/// Private path used by the loop harness's `ah-rest-server` launcher shim.
///
/// Agentic campaigns resolve `ah-rest-server` from `PATH`. On Unix the shim
/// execs a private hard link (or symlink) through this variable so the final
/// server argv retains the unique test root even after it is reparented. The
/// suite cleanup script can then prove ownership on hosts without `/proc`.
const PRIVATE_REST_SERVER_BINARY_ENV: &str = "AH_LOOP_MODES_REST_SERVER_BIN";

/// Which agent CLI each request in `requests` came from, when it can be told.
///
/// One entry per attributable request, in order. See
/// [`proxy::UpstreamRequest::attributed_agent`] for the signatures and why they
/// are what they are.
pub fn attributed_agents(requests: &[proxy::UpstreamRequest]) -> Vec<&'static str> {
    requests.iter().filter_map(|request| request.attributed_agent()).collect()
}

/// A task an `ah exec` workflow run opened on the private daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowTask {
    pub id: String,
    /// The task row's status, as the REST list reports it.
    pub status: String,
    /// The `ah exec <workflow> <args...>` line the run recorded.
    pub prompt: String,
}

/// Why a loop-mode case cannot run on this host.
#[derive(Debug, Clone)]
pub enum Unavailable {
    /// `ah` has not been built.
    AhBinary,
    /// `llm-api-proxy` has not been built.
    ProxyBinary,
    /// The agent CLI this case names is not installed.
    ///
    /// A case in this state SKIPS. It must never fall back to another agent or
    /// to a stand-in: the whole point of the per-agent expansion is that the
    /// case ran that agent, so a substitute would report coverage that does
    /// not exist.
    AgentBinary(String),
    /// The agent is installed and launches, but cannot yet be driven end to end
    /// against the mocked provider.
    ///
    /// This is a SKIP for the same reason as a missing binary and no weaker:
    /// running the case would prove nothing about the agent it names, and
    /// running some other agent in its place would prove nothing at all. The
    /// reason names the exact gap so it is actionable rather than folklore, and
    /// every one of them is recorded as an Outstanding Task under M14 in
    /// `milestones/ah-workflow-commands.milestones.org`.
    NotYetDrivable {
        agent: &'static str,
        detail: &'static str,
    },
}

impl Unavailable {
    pub fn reason(&self) -> String {
        match self {
            Self::AhBinary => "the `ah` binary has not been built".to_string(),
            Self::ProxyBinary => "the `llm-api-proxy` binary has not been built".to_string(),
            Self::AgentBinary(agent) => {
                format!("the `{agent}` agent CLI is not installed on this host")
            }
            Self::NotYetDrivable { agent, detail } => {
                format!("`{agent}` cannot yet be driven against the mocked provider: {detail}")
            }
        }
    }
}

/// What a loop mode needs from the agent it names.
///
/// The distinction is what an agent has to DO, not which API the loop called.
/// An agentic hand-off spawns a session too, but that session only answers —
/// so it needs no more of the agent than an ask does, and a case that only
/// needs an answer can run for an agent whose editing tools are not yet
/// drivable against the mock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seam {
    /// The agent has to ANSWER: a dispatch, or a session whose whole output is
    /// its final message.
    Ask,
    /// The agent has to EDIT the workspace with its own tools, and the loop
    /// reads what it wrote.
    SessionEdit,
}

/// The gap, if any, that stops `agent` being driven through `seam` today.
///
/// Every entry here was established by running the case and reading the
/// failure, not inferred. They are stated as facts about the AGENT's contract
/// so that a fix can be checked against them.
pub fn not_yet_drivable(agent: &str, seam: Seam) -> Option<Unavailable> {
    // Nothing is declared here today.
    //
    // Every entry this list used to carry was a real defect in production code
    // — not a property of the agent — and each was fixed rather than kept:
    //
    //   - `copilot` was handed a host-only base URL, so its BYOK provider
    //     composed `{base}/chat/completions` and 404'd on every call; the CLI
    //     reports that 404 as `Model '<id>' not found on provider (HTTP 404)`,
    //     which is why it was recorded as a missing per-model route on the
    //     mock. It was also given no model, which BYOK refuses to start
    //     without, and none of its `COPILOT_PROVIDER_*` variables were set by
    //     the session launcher at all.
    //   - `gemini` selects its auth method from `security.auth.selectedType` in
    //     the agent home's settings.json, and a proxied launch wrote none —
    //     because the auth type was inferred from which key variables happened
    //     to be exported rather than from the endpoint being custom.
    //
    // The declaration stays because the next gap should be stated here, with
    // its exact symptom, rather than discovered as a mysterious failure — but a
    // gap that turns out to be a defect belongs in the fix, not in this list.
    // The match is kept with no arms rather than collapsed to `None`, because it
    // is the EXTENSION POINT: the next gap is declared by adding an arm here,
    // e.g. `("copilot", Seam::SessionEdit) => Some("…")`. Collapsing it would
    // also drop `seam` from the body and leave the parameter unread.
    #[allow(clippy::match_single_binding)]
    let detail: Option<&'static str> = match (agent, seam) {
        _ => None,
    };
    // The agent names are the `SUPPORTED_AGENTS` literals, so a `&'static str`
    // is available without leaking.
    let agent = SUPPORTED_AGENTS.iter().find(|known| **known == agent)?;
    detail.map(|detail| Unavailable::NotYetDrivable { agent, detail })
}

/// The environment a child `ah` must run with to be hermetic.
///
/// Extracted from `LoopModeTest::env` so a suite OUTSIDE the loop-mode matrix
/// gets exactly the same fence rather than a re-derivation of it. There is one
/// definition of "what it takes to run a real agent against a mocked provider
/// and touch nothing of the developer's", and this is it.
pub fn hermetic_agent_env(
    agent: &str,
    proxy_root: &str,
    agent_home: &Path,
    ah_home: &Path,
    socket_dir: &Path,
    ipc_id: &str,
) -> HashMap<String, String> {
    let mut env = HashMap::new();

    // Pin the ASK seam at the mock provider.
    //
    // `AH_DEFAULT_LLM_PROVIDER_URL` is the environment form of
    // `execution.default_llm_provider_url`: the daemon reads it when it
    // wires the ask service, and `ask_engine` then maps it onto each CLI's
    // own base-URL variable exactly as a deployment's proxy would
    // (`parallel_query::agent_llm_env`). Configuring it is also what makes
    // provider discovery treat an agent as usable without local
    // credentials (`AgentAuthPolicy::ProvidedByProxy`).
    env.insert(
        "AH_DEFAULT_LLM_PROVIDER_URL".to_string(),
        provider_base_url(agent, proxy_root),
    );
    env.insert("AH_DISABLE_KEYCHAIN_FALLBACK".to_string(), "1".to_string());
    // …and the model that endpoint serves.
    //
    // `AH_DEFAULT_LLM_PROVIDER_MODEL` is the env form of
    // `execution.default_model`, and it reaches the ask fan-out and the
    // `llmProvider` injected into a spawned SESSION by the same two paths
    // the URL does. It is set because Copilot's BYOK mode will not start
    // without a model — and it names a model the mock's own `/v1/models`
    // listing carries, because Copilot asks the endpoint whether it serves
    // it and a 404 stops the run.
    env.insert(
        "AH_DEFAULT_LLM_PROVIDER_MODEL".to_string(),
        MOCK_PROVIDER_MODEL.to_string(),
    );

    // …and pin the SESSION seam, and every agent's own variables, at the
    // same place.
    //
    // Set for EVERY supported agent rather than only the one under test: a
    // sub-session that names no agent falls back to the daemon's default
    // (`handlers::sdk::default_agent`, Claude), so pinning only the agent
    // this case drives would leave the default unpinned — which is how the
    // previous harness let a spawned session run the developer's real,
    // credentialed agent in the test's workspace.
    //
    // The key is a placeholder, and that is a fence rather than a
    // formality: it REPLACES whatever real credential the developer has
    // exported, so an agent that ignored its base-URL override cannot
    // authenticate against the real endpoint either.
    for agent in SUPPORTED_AGENTS {
        let base_url = provider_base_url(agent, proxy_root);
        for (name, value) in provider_pinning_env(agent, &base_url) {
            env.insert(name, value);
        }
    }

    // Every agent writes into THIS TEST's home, not the developer's.
    //
    // A real agent keeps a real transcript. `claude` appends one JSONL per
    // session under `~/.claude/projects/<slugified workspace>/`, `codex`
    // one per rollout under `~/.codex/sessions/`, and the others do the
    // same somewhere of their own. Left alone, a full matrix run deposits
    // a hundred-odd files in the developer's home — named after temporary
    // directories that no longer exist — and, worse, reads whatever
    // credentials and settings live there. The previous harness's
    // hermeticity hole was found exactly this way, by snapshotting these
    // directories around a run.
    //
    // `HOME` and `USERPROFILE` move the default location for every agent at
    // once, including the ones this harness has never launched; the
    // per-agent variables are set beside them because `claude` and `codex`
    // consult their own first, so `HOME` alone would not move them. Setting
    // both is what makes the fence hold for an agent that changes its mind
    // about which it prefers.
    env.insert("HOME".to_string(), agent_home.display().to_string());
    env.insert("USERPROFILE".to_string(), agent_home.display().to_string());
    env.insert(
        "XDG_CONFIG_HOME".to_string(),
        agent_home.join(".config").display().to_string(),
    );
    env.insert(
        "XDG_DATA_HOME".to_string(),
        agent_home.join(".local/share").display().to_string(),
    );
    env.insert(
        "CLAUDE_CONFIG_DIR".to_string(),
        agent_home.join(".claude").display().to_string(),
    );
    env.insert(
        "CODEX_HOME".to_string(),
        agent_home.join(".codex").display().to_string(),
    );
    // …and the two Windows roots, which `USERPROFILE` does NOT move.
    //
    // On Windows an application's per-user data lives under `%APPDATA%` /
    // `%LOCALAPPDATA%`, and those are read from the environment rather than
    // derived from `USERPROFILE` — so an agent that uses them walks straight
    // out of the fence the rest of this function builds. `amp` does: it writes
    // one log per thread under `%LOCALAPPDATA%\amp\logs\threads\`, and a matrix
    // run left 60 of them plus a growing `cli.log` in the developer's real
    // profile. The transcripts carry the scenario's text, which is the same
    // leak `~/.claude/projects/` was.
    //
    // Set on every platform rather than behind a `cfg`: a Unix agent that reads
    // them finds this test's directories, and one that does not is unaffected.
    env.insert(
        "APPDATA".to_string(),
        agent_home.join("AppData/Roaming").display().to_string(),
    );
    env.insert(
        "LOCALAPPDATA".to_string(),
        agent_home.join("AppData/Local").display().to_string(),
    );

    // A private daemon per test. The loops ask through `POST /api/v1/ask`,
    // so a daemon is required — and it must be THIS test's, because it
    // carries this test's provider pinning. Sharing the host daemon would
    // answer every test from whatever the developer's daemon is configured
    // with, real credentials included.
    env.insert("AH_HOME".to_string(), ah_home.display().to_string());

    // …and the three daemon paths `AH_HOME` alone does NOT settle, because an
    // explicit override beats it.
    //
    // `ah_daemon::paths` resolves each of the pid file, the control socket and
    // the database as "explicit flag > `AH_DAEMON_*` env > platform default
    // (which itself honors `AH_HOME`)" — and `scripts/run-test-suite.sh`
    // EXPORTS all three for the whole suite, to keep stray daemons out of the
    // developer's real state. Inherited, they outrank this test's `AH_HOME`,
    // so every case discovered the same pid file and control socket and the
    // second case simply REUSED the first case's daemon.
    //
    // That is not a slow-test problem, it is a correctness one, and it is
    // exactly what `assert_only_the_named_agent_spoke` catches. The daemon
    // reads `AH_DEFAULT_LLM_PROVIDER_URL` once, at start-up, to wire the ask
    // fan-out — so a shared daemon dispatches EVERY case's asks at the proxy
    // of whichever case happened to start it. Cases running beside that one
    // then find their own agent's traffic in ITS request log, which reads as
    // "case `x` also sent traffic as [the other four agents]", while their own
    // log stays empty. `Drop` could not clean up either: it reads the pid back
    // from `<ah_home>/server.pid`, which the daemon never wrote.
    //
    // Set to the values `AH_HOME` would have produced, so the daemon keeps
    // living exactly where the rest of this test's state does.
    env.insert(
        "AH_DAEMON_PID_FILE".to_string(),
        ah_home.join("server.pid").display().to_string(),
    );
    env.insert(
        "AH_DAEMON_CONTROL_SOCK".to_string(),
        ah_home.join("daemon.sock").display().to_string(),
    );
    env.insert(
        "AH_DAEMON_DB_PATH".to_string(),
        ah_home.join("daemon.sqlite").display().to_string(),
    );

    // …and this test's own IPC endpoints, which `AH_HOME` does NOT cover.
    //
    // The daemon binds a recording-aggregator endpoint at start-up whose
    // address comes from `ah_core::task_manager_wire`, not from `AH_HOME`:
    // a per-USER path under `$XDG_RUNTIME_DIR`/`$TMPDIR` on Unix and the
    // fixed named pipe `\\.\pipe\agent-harbor-task-manager` on Windows. Two
    // daemons cannot hold one of those at once, so a second test starting
    // while the first still had its daemon up died with "daemon exited
    // during initialisation before signalling readiness".
    env.insert(
        "AH_SOCKET_DIR".to_string(),
        socket_dir.display().to_string(),
    );
    env.insert(
        "AH_TASK_MANAGER_PIPE".to_string(),
        format!(r"\\.\pipe\agent-harbor-task-manager-{}", ipc_id),
    );
    env
}

/// A prepared loop-mode test: workspace, mocked provider, and a private daemon.
pub struct LoopModeTest {
    workspace: PathBuf,
    /// The home every agent this run launches writes into.
    agent_home: PathBuf,
    /// Private binary directory containing ownership-bearing launchers.
    bin_dir: PathBuf,
    /// This test's own IPC endpoint directory.
    socket_dir: PathBuf,
    /// A per-test suffix for the IPC endpoints that are not path-based.
    ipc_id: String,
    ah_home: PathBuf,
    daemon_pid_file: PathBuf,
    daemon_control_socket: PathBuf,
    daemon_db_path: PathBuf,
    task_manager_pipe: PathBuf,
    webui_pid_file: PathBuf,
    daemon_log_file: PathBuf,
    recordings_dir: PathBuf,
    safety_action_store: PathBuf,
    user_preferences_file: PathBuf,
    login_surface_registry: PathBuf,
    sandbox_chroot_staging: PathBuf,
    voice_rest_artifact_dir: PathBuf,
    cache_home: PathBuf,
    private_rest_server_binary: Option<PathBuf>,
    agent: String,
    ah: PathBuf,
    proxy: proxy::LlmProxy,
    daemon_process: TestDaemonEnvironment,
    root: Option<tempfile::TempDir>,
}

/// The repository root, three levels up from this crate.
pub fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .expect("crate is three levels below the workspace root")
}

/// Resolve a harness executable from explicit inputs.
///
/// Harness-specific overrides are authoritative: a configured override must
/// name an executable file, or resolution fails instead of silently selecting
/// a lower-priority artifact. Cargo's own binary pointer and target directory
/// follow through the shared resolver when no override was configured, and an
/// optional PATH result is strictly a last resort. Every candidate must be an
/// executable file.
fn resolve_harness_binary(
    name: &str,
    explicit_override: Option<&OsStr>,
    cargo_bin_exe: Option<&OsStr>,
    target_dir: &Path,
    path_fallback: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = explicit_override.map(PathBuf::from) {
        return ah_test_paths::is_executable_file(&path).then_some(path);
    }
    ah_test_paths::find_executable_with_inputs(name, cargo_bin_exe, target_dir).or_else(|| {
        path_fallback
            .filter(|path| ah_test_paths::is_executable_file(path))
            .map(Path::to_path_buf)
    })
}

/// The `ah` binary under test, or `None` when it has not been built.
///
/// `AH_CLI_BINARY` is the test runner's explicit runtime override and fails
/// closed when invalid. Otherwise resolution honors Cargo's binary pointer and
/// `CARGO_TARGET_DIR`; PATH is a final fallback only after the current build
/// output has been searched.
pub fn ah_binary() -> Option<PathBuf> {
    let explicit_override = std::env::var_os("AH_CLI_BINARY");
    let cargo_bin_exe = std::env::var_os("CARGO_BIN_EXE_ah");
    let path_fallback = explicit_override.is_none().then(|| which::which("ah").ok()).flatten();
    resolve_harness_binary(
        "ah",
        explicit_override.as_deref(),
        cargo_bin_exe.as_deref(),
        ah_test_paths::target_dir(),
        path_fallback.as_deref(),
    )
}

/// Resolve the compiled `scripted-agent` from explicit inputs.
///
/// The harness-specific override is authoritative and fails resolution unless
/// it names an executable file. With no override, the shared resolver applies
/// the same validation to Cargo's package-binary pointer and to profile
/// artifacts under `target_dir`.
fn resolve_scripted_agent_binary(
    explicit_override: Option<&OsStr>,
    cargo_bin_exe: Option<&OsStr>,
    target_dir: &Path,
) -> Option<PathBuf> {
    resolve_harness_binary(
        "scripted-agent",
        explicit_override,
        cargo_bin_exe,
        target_dir,
        None,
    )
}

/// The agent CLI `agent` names, or `None` when it is not installed.
pub fn agent_binary(agent: &str) -> Option<PathBuf> {
    which::which(agent).ok()
}

/// The compiled `scripted-agent`, built alongside this test crate.
///
/// `AH_SCRIPTED_AGENT_BIN` is an authoritative operator override and fails
/// closed when invalid. Otherwise resolution follows Cargo's binary pointer
/// and `CARGO_TARGET_DIR` contract through `ah-test-paths`, including relative
/// target directories and the platform executable suffix.
pub fn scripted_agent_binary() -> Option<PathBuf> {
    let explicit_override = std::env::var_os("AH_SCRIPTED_AGENT_BIN");
    let cargo_bin_exe = std::env::var_os("CARGO_BIN_EXE_scripted-agent");
    resolve_scripted_agent_binary(
        explicit_override.as_deref(),
        cargo_bin_exe.as_deref(),
        ah_test_paths::target_dir(),
    )
}

pub fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// What stops a case for `agent` driving `seam` from running here, if anything.
pub fn unavailable_for(agent: &str, seam: Seam) -> Option<Unavailable> {
    if ah_binary().is_none() {
        return Some(Unavailable::AhBinary);
    }
    if proxy::proxy_binary().is_none() {
        return Some(Unavailable::ProxyBinary);
    }
    if agent_binary(agent).is_none() {
        return Some(Unavailable::AgentBinary(agent.to_string()));
    }
    not_yet_drivable(agent, seam)
}

/// Make `workspace` a git repository with a deterministic identity.
fn init_git_repo(workspace: &Path) -> Result<()> {
    let git = |args: &[&str]| -> Result<()> {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(workspace)
            .reliable_output()
            .with_context(|| format!("running `git {}`", args.join(" ")))?;
        anyhow::ensure!(
            output.status.success(),
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    // `--initial-branch` rather than the host's `init.defaultBranch`, so the
    // branch a `--delivery branch` campaign forks from is the same everywhere.
    git(&["init", "--initial-branch", "main"])?;
    git(&["config", "user.email", "loop-modes@example.invalid"])?;
    git(&["config", "user.name", "Loop Modes E2E"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    Ok(())
}

/// Give standalone campaign REST servers an argv identity below the test root.
///
/// Linux can recover a hard-killed test's helpers from their inherited suite
/// environment. macOS only exposes flattened `ps` output to the shell cleanup
/// fallback, while Windows exposes the executable path through CIM. A private
/// executable path supplies the same exact temp-root proof on those hosts,
/// using a hard link when possible to avoid copying a large debug binary for
/// every matrix cell.
fn install_private_rest_server_launcher(
    root: &Path,
    bin_dir: &Path,
    ah_binary: &Path,
) -> Result<Option<PathBuf>> {
    let sibling =
        ah_binary.with_file_name(format!("ah-rest-server{}", std::env::consts::EXE_SUFFIX));
    let source = ah_test_paths::is_executable_file(&sibling)
        .then_some(sibling)
        .or_else(|| which::which("ah-rest-server").ok());
    let Some(source) = source else {
        // Modes that need this binary already report its absence through the
        // production command. Modes that use only the unified daemon should
        // remain independently runnable.
        return Ok(None);
    };
    let source = source
        .canonicalize()
        .with_context(|| format!("canonicalize REST server binary {}", source.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let private_dir = root.join("rest-server-bin");
        std::fs::create_dir_all(&private_dir)
            .context("create private REST server bin directory")?;
        let private_binary = private_dir.join("ah-rest-server");
        if let Err(link_error) = std::fs::hard_link(&source, &private_binary) {
            symlink(&source, &private_binary).with_context(|| {
                format!(
                    "link private REST server binary {} to {} after hard-link failure: {link_error}",
                    private_binary.display(),
                    source.display()
                )
            })?;
        }

        // `Command::new("ah-rest-server")` preserves that literal as argv[0]
        // after PATH lookup. The shim execs the private absolute path so a
        // detached final process retains the ownership-bearing path in argv.
        let launcher = bin_dir.join("ah-rest-server");
        std::fs::write(
            &launcher,
            format!("#!/bin/sh\nexec \"${PRIVATE_REST_SERVER_BINARY_ENV}\" \"$@\"\n"),
        )
        .context("write private REST server launcher")?;
        let mut permissions = std::fs::metadata(&launcher)?.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&launcher, permissions)
            .context("make private REST server launcher executable")?;
        Ok(Some(private_binary))
    }

    #[cfg(windows)]
    {
        // Windows installs straight into `bin_dir`: CIM reports the executable
        // path, so the ownership proof needs no separate private directory the
        // way the Unix symlink-shim arm does. `root` is therefore unused here,
        // matching the explicit discard in the fallback arm below.
        let _ = root;
        let private_binary =
            bin_dir.join(format!("ah-rest-server{}", std::env::consts::EXE_SUFFIX));
        if std::fs::hard_link(&source, &private_binary).is_err() {
            std::fs::copy(&source, &private_binary).with_context(|| {
                format!(
                    "install private REST server binary {} from {}",
                    private_binary.display(),
                    source.display()
                )
            })?;
        }
        Ok(Some(private_binary))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (root, bin_dir, source);
        Ok(None)
    }
}

impl LoopModeTest {
    /// Prepare a workspace whose provider is `scenario_file` (a file in this
    /// crate's `scenarios/`), driving `agent`'s real binary.
    pub fn new(agent: &str, scenario_file: &str) -> Result<Self> {
        Self::with_scenario_path(agent, &scenarios_dir().join(scenario_file))
    }

    /// The same, for a scenario that lives with ANOTHER suite.
    ///
    /// A suite outside the loop-mode matrix that drives a real agent against
    /// the mocked provider gets exactly this harness's fence rather than a
    /// re-derivation of it, while keeping its scenarios beside its own tests
    /// (`tests/unified-e2e/scenarios/`, say).
    pub fn with_scenario_path(agent: &str, scenario_path: &Path) -> Result<Self> {
        let ah = ah_binary().context("the `ah` binary has not been built")?;
        anyhow::ensure!(
            agent_binary(agent).is_some(),
            "the `{agent}` agent CLI is not installed; a loop-mode case must SKIP rather than \
             run a stand-in"
        );
        // An agent this harness cannot pin at the mock has no hermetic form,
        // and running it would send the developer's credentials to a real
        // provider. Refused here rather than discovered from a bill.
        anyhow::ensure!(
            !provider_pinning_env(agent, "http://127.0.0.1:1/v1").is_empty(),
            "no provider override is known for `{agent}`; refusing to run it, because an agent \
             that cannot be pinned at the mock would reach a real provider"
        );

        let root = tempfile::tempdir().context("create test root")?;
        let workspace = root.path().join("workspace");
        let ah_home = root.path().join("ah-home");
        let agent_home = root.path().join("agent-home");
        let bin_dir = root.path().join("bin");
        let socket_dir = root.path().join("sockets");
        let evidence = root.path().join("llm-mock");
        let daemon_pid_file = ah_home.join("server.pid");
        let daemon_control_socket = socket_dir.join("daemon.sock");
        let daemon_db_path = ah_home.join("daemon.sqlite");
        let webui_pid_file = ah_home.join("webui.pid");
        let daemon_log_file = ah_home.join("daemon.log");
        let recordings_dir = ah_home.join("recordings");
        let safety_action_store = ah_home.join("safety-action-store");
        let user_preferences_file = ah_home.join("preferences.json");
        let login_surface_registry = root.path().join("login-surfaces");
        let sandbox_chroot_staging = root.path().join("sandbox-chroot");
        let voice_rest_artifact_dir = root.path().join("voice-rest-artifacts");
        // The Git snapshot provider materializes a session's worktree under
        // `<cache>/ah/git-worktrees` (`AH_CACHE_HOME`, else `XDG_CACHE_HOME`).
        // Inside the temp root, a session that keeps its worktree (a completed
        // one, or the branch a resume forks) vanishes with the test instead of
        // being left in the suite's shared cache.
        let cache_home = root.path().join("cache");
        std::fs::create_dir_all(&workspace)?;
        std::fs::create_dir_all(&ah_home)?;
        std::fs::create_dir_all(&bin_dir)?;
        // Created eagerly, not left for the agent to make: `codex` refuses to
        // start when `CODEX_HOME` names a path that does not exist yet, and
        // several others silently fall back to the real home instead.
        for agent_dir in [
            ".claude",
            ".codex",
            ".gemini",
            ".copilot",
            ".config",
            ".local/share",
            // The Windows roots `hermetic_agent_env` points `%APPDATA%` and
            // `%LOCALAPPDATA%` at. Created for the same reason as the rest:
            // an agent handed a data root that does not exist can fall back to
            // the real one, which is the leak this fence exists to stop.
            "AppData/Roaming",
            "AppData/Local",
        ] {
            std::fs::create_dir_all(agent_home.join(agent_dir))?;
        }
        std::fs::create_dir_all(&socket_dir)?;
        std::fs::create_dir_all(&recordings_dir)?;
        std::fs::create_dir_all(&safety_action_store)?;
        std::fs::create_dir_all(&login_surface_registry)?;
        std::fs::create_dir_all(&sandbox_chroot_staging)?;
        std::fs::create_dir_all(&voice_rest_artifact_dir)?;
        std::fs::create_dir_all(&cache_home)?;
        // A per-test identity for the IPC endpoints AH_HOME does NOT cover.
        // Derived from the temp root's own name, which is already unique.
        let ipc_id = root
            .path()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| std::process::id().to_string());
        let task_manager_pipe =
            PathBuf::from(format!(r"\\.\pipe\agent-harbor-task-manager-{ipc_id}"));

        let private_rest_server_binary =
            install_private_rest_server_launcher(root.path(), &bin_dir, &ah)?;
        // The workspace is a git repository, because a real one is.
        //
        // A refinement campaign's default delivery is `commit`: every round that
        // applies findings runs `ah spec checkpoint`, which stages and commits
        // the documents it touched. Outside a repository that step fails with
        // `not a git repository` and takes the round with it. `codex` also
        // refuses to run outside a repository at all ("Not inside a trusted
        // directory"), so a real-agent harness needs one before it can start.
        init_git_repo(&workspace)?;

        let scenario_path = scenario_path.to_path_buf();
        anyhow::ensure!(
            scenario_path.exists(),
            "scenario {} does not exist",
            scenario_path.display()
        );

        let proxy = proxy::LlmProxy::start(&scenario_path, agent, &evidence, &workspace)?;
        let daemon_process = TestDaemonEnvironment::new(
            daemon_pid_file.clone(),
            daemon_control_socket.clone(),
            ah.clone(),
        );

        Ok(Self {
            workspace,
            agent_home,
            bin_dir,
            socket_dir,
            ipc_id,
            ah_home,
            daemon_pid_file,
            daemon_control_socket,
            daemon_db_path,
            task_manager_pipe,
            webui_pid_file,
            daemon_log_file,
            recordings_dir,
            safety_action_store,
            user_preferences_file,
            login_surface_registry,
            sandbox_chroot_staging,
            voice_rest_artifact_dir,
            cache_home,
            private_rest_server_binary,
            agent: agent.to_string(),
            ah,
            proxy,
            daemon_process,
            root: Some(root),
        })
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// The mocked provider's base URL for this test's agent, as an
    /// operator would configure it ([`provider_base_url`]).
    pub fn provider_url(&self) -> String {
        provider_base_url(&self.agent, self.proxy.root_url())
    }

    /// The `ah` binary every process of this test runs.
    pub fn ah_binary_path(&self) -> &Path {
        &self.ah
    }

    /// The environment of a further `ah` process of this test that runs agents
    /// of its own — an enrollment daemon serving as an organization's
    /// executor, say: the same provider pinning and agent home as every other
    /// agent of this test ([`hermetic_agent_env`]) and this test's `PATH`, with
    /// `ah_home` and `socket_dir` its own, so it shares no daemon state with
    /// this test's private daemon.
    pub fn agent_process_env(&self, ah_home: &Path, socket_dir: &Path) -> HashMap<String, String> {
        let ipc_id = format!(
            "{}-{}",
            self.ipc_id,
            ah_home.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
        );
        let mut env = hermetic_agent_env(
            &self.agent,
            self.proxy.root_url(),
            &self.agent_home,
            ah_home,
            socket_dir,
            &ipc_id,
        );
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.bin_dir.clone()).chain(std::env::split_paths(&inherited)),
        )
        .expect("the loop-mode binary directory is a valid PATH entry");
        env.insert("PATH".to_string(), path.to_string_lossy().into_owned());
        env.insert("AH_BIN".to_string(), self.ah.display().to_string());
        env
    }

    /// Everything the agents actually sent upstream, one entry per REQUEST.
    pub fn upstream_requests(&self) -> Vec<proxy::UpstreamRequest> {
        proxy::read_request_log(self.proxy.request_log_path())
    }

    /// Everything the mocked provider ANSWERED, one entry per response.
    ///
    /// The request log says what the agent sent; this says what it got back,
    /// which is where a scripted directive that never appears in a prompt —
    /// per-turn token usage — becomes observable end to end.
    pub fn upstream_responses(&self) -> Vec<proxy::UpstreamResponse> {
        proxy::read_response_log(self.proxy.request_log_path())
    }

    /// Every `(input, output)` pair the provider reported, deduplicated.
    ///
    /// Read off the wire rather than off the scenario file: the assertion is
    /// that the mock EMITTED what the scenario scripted, and a reader that
    /// consulted the scenario would assert nothing.
    pub fn upstream_usage_pairs(&self) -> Vec<(u64, u64)> {
        let mut pairs: Vec<(u64, u64)> = self
            .upstream_responses()
            .iter()
            .flat_map(|response| response.usage_blocks())
            .filter_map(|usage| {
                let read = |names: [&str; 2]| {
                    names.iter().find_map(|name| usage.get(*name).and_then(|v| v.as_u64()))
                };
                Some((
                    read(["input_tokens", "prompt_tokens"])?,
                    read(["output_tokens", "completion_tokens"])?,
                ))
            })
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }

    /// Every prompt that opened an agent run, in order.
    ///
    /// This is the successor to the old harness's shim-side prompt trace, and
    /// it is stricter: the shim recorded what a stand-in was ASKED, while this
    /// records what the real agent actually SENT to the provider — system
    /// prompt included, after the agent's own assembly. A loop whose prompt
    /// never reached the model now fails here even if it reached the CLI.
    pub fn agent_prompts(&self) -> Vec<String> {
        self.upstream_requests()
            .into_iter()
            .filter(|request| request.is_conversation_opening() && !request.is_agent_housekeeping())
            .map(|request| {
                let mut text = request.system_text();
                text.push('\n');
                text.push_str(&request.user_texts().join("\n"));
                text
            })
            .collect()
    }

    /// Private Agent Harbor state root passed to every child.
    pub fn ah_home(&self) -> &Path {
        &self.ah_home
    }

    /// Exact private daemon PID-file path passed to every child.
    pub fn daemon_pid_file_path(&self) -> &Path {
        &self.daemon_pid_file
    }

    /// Exact private daemon control endpoint passed to every child.
    pub fn daemon_control_socket(&self) -> &Path {
        &self.daemon_control_socket
    }

    /// Exact private daemon database path passed to every child.
    pub fn daemon_db_path(&self) -> &Path {
        &self.daemon_db_path
    }

    /// Private base directory for path-based IPC endpoints.
    pub fn socket_dir(&self) -> &Path {
        &self.socket_dir
    }

    /// Private Windows task-manager pipe name passed on every platform.
    pub fn task_manager_pipe(&self) -> &Path {
        &self.task_manager_pipe
    }

    /// Exact private legacy WebUI PID-shim path.
    pub fn webui_pid_file(&self) -> &Path {
        &self.webui_pid_file
    }

    /// Private full log shared by this harness's `ah` clients and daemon.
    pub fn daemon_log_file(&self) -> &Path {
        &self.daemon_log_file
    }

    /// Private session-recording root passed to the daemon and its clients.
    pub fn recordings_dir(&self) -> &Path {
        &self.recordings_dir
    }

    /// Private durable emergency-action store used by this daemon.
    pub fn safety_action_store(&self) -> &Path {
        &self.safety_action_store
    }

    /// Private single-user preferences file used by this REST server.
    pub fn user_preferences_file(&self) -> &Path {
        &self.user_preferences_file
    }

    /// Private desktop-login surface registry passed to every child.
    pub fn login_surface_registry(&self) -> &Path {
        &self.login_surface_registry
    }

    /// Private sandbox chroot staging directory passed to every child.
    pub fn sandbox_chroot_staging(&self) -> &Path {
        &self.sandbox_chroot_staging
    }

    /// Private artifact directory used by REST voice operations.
    pub fn voice_rest_artifact_dir(&self) -> &Path {
        &self.voice_rest_artifact_dir
    }

    /// Private standalone REST server executable, when one was discoverable.
    pub fn private_rest_server_binary(&self) -> Option<&Path> {
        self.private_rest_server_binary.as_deref()
    }

    /// Read this harness's daemon identity from its exact configured PID file.
    pub fn daemon_pid_file(&self) -> Result<DaemonPidFile> {
        read_pid_file(&self.daemon_pid_file).with_context(|| {
            format!(
                "read private daemon PID file {}",
                self.daemon_pid_file.display()
            )
        })
    }

    /// Terminate every process proven to belong to this harness's daemon namespace.
    pub fn cleanup(&self) -> Result<Vec<u32>> {
        self.daemon_process.terminate()
    }

    /// Every prompt the loop sent, for diagnosing a failure.
    pub fn prompt_trace(&self) -> String {
        self.agent_prompts()
            .into_iter()
            .map(|prompt| format!("=== prompt ===\n{prompt}\n=== end ===\n"))
            .collect()
    }

    /// How many agent RUNS opened with a prompt containing `marker`.
    ///
    /// Counted over conversation openings rather than over requests: one agent
    /// run is one opening plus a follow-up per tool result, so counting
    /// requests would count turns. This is what makes "a supervisor that ended
    /// cleanly must not be relaunched" assertable.
    pub fn agent_runs_containing(&self, marker: &str) -> usize {
        self.agent_prompts().iter().filter(|prompt| prompt.contains(marker)).count()
    }

    /// The API dialects the agents used, deduplicated.
    ///
    /// The matrix's whole justification is that the supported agents do not
    /// share a contract. This is the evidence for it: a `claude` case must show
    /// `anthropic` on the wire and a `codex` case `openai`, so five cases that
    /// were secretly one agent would show one dialect.
    pub fn upstream_dialects(&self) -> Vec<String> {
        let mut dialects: Vec<String> =
            self.upstream_requests().iter().map(|r| r.dialect().to_string()).collect();
        dialects.sort();
        dialects.dedup();
        dialects
    }

    /// What the mock provider itself reported, for a failure message.
    pub fn provider_log(&self) -> String {
        self.proxy.server_log()
    }

    /// Fail unless this run's LLM traffic actually went to the mock.
    ///
    /// The fence the milestone asks for has two halves. The first is that every
    /// agent is pinned at the mock and handed a placeholder key, so a misrouted
    /// request cannot authenticate anywhere real. The second is this: a run
    /// that produced NO upstream request here did not talk to the mock, and the
    /// only other place it could have talked to is a real provider — so the
    /// silence is a failure rather than a pass.
    pub fn assert_llm_traffic_was_mocked(&self) {
        let requests = self.upstream_requests();
        assert!(
            !requests.is_empty(),
            "no LLM request reached the mock provider under agent `{}`. A loop that reached an \
             agent but produced no upstream traffic either never called the model or called a \
             different endpoint; neither may pass.\n--- provider log ---\n{}",
            self.agent,
            self.provider_log()
        );
    }

    /// Which agent CLIs actually spoke to this test's mock, deduplicated.
    ///
    /// The evidence a case ran the agent it names, read off what the CLIs put
    /// on the wire rather than off anything the harness configured — the
    /// server's own `agent` label is its `--agent-type` flag, i.e. the case's
    /// own declaration, so it cannot contradict the case.
    pub fn upstream_agents(&self) -> Vec<&'static str> {
        let mut agents = attributed_agents(&self.upstream_requests());
        agents.sort_unstable();
        agents.dedup();
        agents
    }

    /// Fail unless the agent this case NAMES ran, and no other agent did.
    ///
    /// This is the assertion the per-agent expansion rests on, and both halves
    /// are load-bearing:
    ///
    /// - **the named agent ran.** Without it a case proves only that some CLI
    ///   reached the mock, which is what let `design_agentic` and
    ///   `spec_refine_agentic` run `claude` under four other agents' names and
    ///   pass. The predecessor of this assertion could only discriminate
    ///   `claude` and `codex`, and it was called from ONE driver, so 5 cases of
    ///   98 asserted anything at all about which agent had answered.
    /// - **no OTHER agent ran.** A campaign spawns sessions as well as making
    ///   asks, and a session that names no agent falls back to the daemon's
    ///   default. So a mode could dispatch its asks to the agent under test and
    ///   quietly do the actual EDITING with Claude — reaching every assertion
    ///   about the documents, under an agent the case never named. That is a
    ///   real defect (it was two of them), not a tolerance, so it fails here.
    ///
    /// An unattributable request is neither: see
    /// [`proxy::UpstreamRequest::attributed_agent`].
    pub fn assert_only_the_named_agent_spoke(&self) {
        self.assert_llm_traffic_was_mocked();
        let seen = self.upstream_agents();
        assert!(
            seen.contains(&self.agent.as_str()),
            "case `{}` produced no request attributable to `{}`; the mock heard from {seen:?}. \
             Either the loop is running an agent the case did not name, or `{}`'s wire signature \
             changed.\n--- provider log ---\n{}",
            self.agent,
            self.agent,
            self.agent,
            self.provider_log()
        );
        let foreign: Vec<&str> =
            seen.iter().copied().filter(|agent| *agent != self.agent).collect();
        assert!(
            foreign.is_empty(),
            "case `{}` also sent traffic as {foreign:?}. A phase of this mode is spawning a \
             session (or an ask) without naming the campaign's agent, so it falls back to the \
             daemon's default and the case tests an agent it was not written for.\n--- prompts \
             sent upstream ---\n{}",
            self.agent,
            self.prompt_trace()
        );
    }

    /// The environment a child `ah` runs with.
    fn env(&self) -> HashMap<OsString, OsString> {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.bin_dir.clone()).chain(std::env::split_paths(&inherited)),
        )
        .expect("the loop-mode binary directory is a valid PATH entry");

        let mut env = hermetic_agent_env(
            &self.agent,
            self.proxy.root_url(),
            &self.agent_home,
            &self.ah_home,
            &self.socket_dir,
            &self.ipc_id,
        )
        .into_iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect::<HashMap<_, _>>();
        env.insert("PATH".into(), path);

        // A private daemon per test. Explicitly replace every discovery and
        // state endpoint because each direct child otherwise inherits the
        // suite wrapper's overrides, and those take precedence over AH_HOME.
        // The detached daemon copies this child's environment, so these values
        // define one ownership namespace from the launcher through every
        // replacement client and descendant.
        for (key, path) in [
            ("AH_HOME", &self.ah_home),
            ("AH_DAEMON_PID_FILE", &self.daemon_pid_file),
            ("AH_DAEMON_CONTROL_SOCK", &self.daemon_control_socket),
            ("AH_DAEMON_DB_PATH", &self.daemon_db_path),
            ("AH_SOCKET_DIR", &self.socket_dir),
            ("AH_TASK_MANAGER_PIPE", &self.task_manager_pipe),
            ("AH_WEBUI_PID_FILE", &self.webui_pid_file),
            ("AH_LOG_FILE", &self.daemon_log_file),
            ("AH_RECORDINGS_DIR", &self.recordings_dir),
            ("AH_SAFETY_ACTION_STORE_DIR", &self.safety_action_store),
            ("AH_USER_PREFERENCES_PATH", &self.user_preferences_file),
            ("AH_BIN", &self.ah),
            (
                "AH_LOGIN_SURFACE_REGISTRY_DIR",
                &self.login_surface_registry,
            ),
            ("AH_SANDBOX_CHROOT_STAGING", &self.sandbox_chroot_staging),
            ("AH_VOICE_REST_ARTIFACT_DIR", &self.voice_rest_artifact_dir),
            ("AH_CACHE_HOME", &self.cache_home),
        ] {
            env.insert(key.into(), path.as_os_str().to_os_string());
        }
        if let Some(path) = &self.private_rest_server_binary {
            env.insert(
                PRIVATE_REST_SERVER_BINARY_ENV.into(),
                path.as_os_str().to_os_string(),
            );
        }
        // Port zero asks the OS for a private listener. An ambient fixed port
        // would otherwise make concurrent private daemons contend even after
        // their filesystem endpoints were separated.
        env.insert("AH_REST_HOST".into(), "127.0.0.1".into());
        env.insert("AH_REST_PORT".into(), "0".into());

        // This test's own IPC endpoints that `AH_HOME` does not cover.
        //
        // The daemon binds a recording-aggregator endpoint at start-up whose
        // address comes from `ah_core::task_manager_wire`, not from `AH_HOME`:
        // a per-USER path under `$XDG_RUNTIME_DIR`/`$TMPDIR` on Unix and the
        // fixed named pipe `\\.\pipe\agent-harbor-task-manager` on Windows. Two
        // daemons cannot hold one of those at once, so a second test starting
        // while the first still had its daemon up died with "daemon exited
        // during initialisation before signalling readiness" — with the real
        // reason nowhere in the test's own output.
        //
        // Both documented overrides are set above on every platform so the
        // isolation does not depend on which endpoint representation this host
        // uses.
        env
    }

    fn configure_command(&self, command: &mut std::process::Command) {
        // These inherited aliases either identify an already-running endpoint
        // or change how the daemon executable/runtime is selected. They must
        // be absent rather than redirected: the production launcher obtains
        // fresh child endpoints from this private daemon and uses the AH_BIN
        // pin supplied above when it auto-starts that daemon.
        for key in [
            "AH_ACP_TEST_INPROC_DAEMON",
            "AH_ACTIVATION_STORE",
            "AH_DAEMON_CLIENT_NO_AUTOSPAWN",
            "AH_DAEMON_INPROC",
            "AH_DAEMON_PAYLOAD_ROOT",
            "AH_DAEMON_SOCKET",
            "AH_DAEMON_URL",
            "AH_FLEET_URL",
            "AH_NOTIFICATION_SOCKET",
            "AH_RECORDER_IPC_SOCKET",
            "AH_RECORDER_SOCKET",
            "AH_REMOTE_SERVER",
            "AH_REST_BASE_URL",
            "AH_REST_BEARER",
            "AH_REST_TOKEN",
            "AH_RUNTIME_GC_ROOT",
            "AH_RUNTIME_ROOT",
            "AH_RUNTIME_ROOT_CHANNEL",
            "AH_RUNTIME_VERSION",
            "AH_SDK_BASE_URL",
            "AH_SDK_TOKEN",
            "AH_SERVER_PORT",
            // Which session the caller is RUNNING AS, which the ah-lib spawn
            // path parents its fan-out to
            // (`ah-lib/loops/spawn-parentage.ts`). Inherited from a developer
            // who happens to run this suite from inside an `ah` session, it
            // would parent the suite's own sub-sessions to a session in the
            // developer's daemon — and `fan_out_parentage.rs`, which SETS this
            // deliberately, would stop being able to tell its own value from an
            // ambient one. A test that wants an enclosing session asks for one.
            "AH_SESSION_ID",
            "AH_TASK_MANAGER_DIRECT_SOCKET",
            "AH_TASK_MANAGER_SOCKET",
            PRIVATE_REST_SERVER_BINARY_ENV,
        ] {
            command.env_remove(key);
        }
        command.envs(self.env());
    }

    /// Run `ah <args>` in the workspace and return `(stdout, stderr, ok)`.
    pub fn run_ah(&self, args: &[&str]) -> (String, String, bool) {
        self.run_ah_with_env(args, &[])
    }

    /// Run `ah <args>` with `extra` on top of the hermetic environment.
    ///
    /// `extra` is applied AFTER the fence, so it can set a variable
    /// [`Self::configure_command`] removes. Exactly one thing needs that today
    /// and it is worth the seam: `AH_SESSION_ID`, which names the session the
    /// caller is running as. It is scrubbed from the fence precisely so an
    /// ambient one cannot leak in, which leaves a test that wants to run a
    /// command *inside* a session no way to say so.
    pub fn run_ah_with_env(&self, args: &[&str], extra: &[(&str, &str)]) -> (String, String, bool) {
        let mut command = std::process::Command::new(&self.ah);
        command.args(args).current_dir(&self.workspace);
        self.configure_command(&mut command);
        for (key, value) in extra {
            command.env(key, value);
        }
        let output = command.reliable_output().expect("spawn ah");
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            output.status.success(),
        )
    }

    /// Start `ah <args>` in the background, with `extra` on top of the
    /// hermetic environment, and return the running child.
    ///
    /// For a case that has to act WHILE the command runs — answer the
    /// question a speculating loop is waiting on, say — rather than only read
    /// what it left behind. Both streams go to files under the test root (the
    /// returned paths), so a long run cannot stall on a full pipe and its full
    /// output survives for a failure message.
    pub fn spawn_ah_with_env(
        &self,
        args: &[&str],
        extra: &[(&str, &str)],
    ) -> Result<(std::process::Child, PathBuf, PathBuf)> {
        let root = self.root.as_ref().context("the test root is still owned by the harness")?;
        let stamp = format!(
            "{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
        );
        let stdout_path = root.path().join(format!("ah-{stamp}.stdout"));
        let stderr_path = root.path().join(format!("ah-{stamp}.stderr"));
        let mut command = std::process::Command::new(&self.ah);
        command
            .args(args)
            .current_dir(&self.workspace)
            .stdout(std::fs::File::create(&stdout_path)?)
            .stderr(std::fs::File::create(&stderr_path)?);
        self.configure_command(&mut command);
        for (key, value) in extra {
            command.env(key, value);
        }
        let child = command.spawn().context("spawn ah in the background")?;
        Ok((child, stdout_path, stderr_path))
    }

    /// Give the workspace repository a first commit.
    ///
    /// A git worktree is cut from a commit, and the harness's repository is
    /// created empty. A case whose sessions run in `--working-copy worktree`
    /// therefore needs one, exactly as a real project has one.
    pub fn commit_workspace_baseline(&self) -> Result<()> {
        std::fs::write(self.workspace.join("README.md"), "# Loop-mode workspace\n")?;
        for args in [
            &["add", "README.md"][..],
            &["commit", "--quiet", "-m", "baseline"][..],
        ] {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&self.workspace)
                .reliable_output()
                .with_context(|| format!("running `git {}`", args.join(" ")))?;
            anyhow::ensure!(
                output.status.success(),
                "`git {}` failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    /// `GET /api/v1{path}` on the private daemon: the status and the JSON body
    /// (`Null` when the body is not JSON, as for a bare `404`).
    ///
    /// A non-2xx status is returned rather than raised, because "the daemon no
    /// longer has this session" is an answer a case asserts on.
    pub fn rest_get(&self, path: &str) -> Result<(u16, serde_json::Value)> {
        match ureq::get(&self.rest_url(path)?).call() {
            Ok(response) => Ok((response.status(), response.into_json().unwrap_or_default())),
            Err(ureq::Error::Status(code, response)) => {
                Ok((code, response.into_json().unwrap_or_default()))
            }
            Err(error) => Err(error).with_context(|| format!("GET {path}")),
        }
    }

    /// `POST /api/v1{path}` with a JSON body, returning status and JSON body as
    /// [`Self::rest_get`] does.
    pub fn rest_post(
        &self,
        path: &str,
        body: serde_json::Value,
    ) -> Result<(u16, serde_json::Value)> {
        match ureq::post(&self.rest_url(path)?).send_json(body) {
            Ok(response) => Ok((response.status(), response.into_json().unwrap_or_default())),
            Err(ureq::Error::Status(code, response)) => {
                Ok((code, response.into_json().unwrap_or_default()))
            }
            Err(error) => Err(error).with_context(|| format!("POST {path}")),
        }
    }

    /// The private daemon's REST base URL (`http://127.0.0.1:<port>`), for a
    /// command that names it as its server (`ah agent start --server <url>`).
    pub fn daemon_base_url(&self) -> Result<String> {
        self.daemon_rest_base_url()
    }

    /// `PUT /api/v1{path}` with a JSON body, returning status and JSON body as
    /// [`Self::rest_get`] does.
    pub fn rest_put(
        &self,
        path: &str,
        body: serde_json::Value,
    ) -> Result<(u16, serde_json::Value)> {
        match ureq::put(&self.rest_url(path)?).send_json(body) {
            Ok(response) => Ok((response.status(), response.into_json().unwrap_or_default())),
            Err(ureq::Error::Status(code, response)) => {
                Ok((code, response.into_json().unwrap_or_default()))
            }
            Err(error) => Err(error).with_context(|| format!("PUT {path}")),
        }
    }

    /// `POST /api/v1{path}` as `task_id`'s SDK: a task-scoped token minted the
    /// way `ah exec` mints one (`POST /tasks/{id}/sdk-token`), presented as
    /// `Authorization: AhSdkToken <token>` — the credential an `ah-lib` loop's
    /// `sdk.spawnSession` carries.
    pub fn sdk_post(
        &self,
        task_id: &str,
        path: &str,
        body: serde_json::Value,
    ) -> Result<(u16, serde_json::Value)> {
        let (status, minted) = self.rest_post(
            &format!("/tasks/{task_id}/sdk-token"),
            serde_json::json!({}),
        )?;
        anyhow::ensure!(
            status < 300,
            "minting an SDK token for {task_id} answered {status}: {minted}"
        );
        let token = minted["token"].as_str().context("a minted SDK token")?.to_string();
        match ureq::post(&self.rest_url(path)?)
            .set("Authorization", &format!("AhSdkToken {token}"))
            .send_json(body)
        {
            Ok(response) => Ok((response.status(), response.into_json().unwrap_or_default())),
            Err(ureq::Error::Status(code, response)) => {
                Ok((code, response.into_json().unwrap_or_default()))
            }
            Err(error) => Err(error).with_context(|| format!("SDK POST {path}")),
        }
    }

    /// Run `ah <args>` and stop it — and everything it started — as soon as
    /// `stop_after` appears on stdout, or after `seconds`, whichever is first.
    ///
    /// Some modes hand off to a phase this harness does not script: `ah spec
    /// new --deep` chains into a refinement campaign, which launches a
    /// supervising agent under a relaunch watchdog and a campaign REST server
    /// beside it. The generation half is still worth asserting, so the run is
    /// stopped at the hand-off and whatever it produced first is returned.
    ///
    /// Stopping at the marker rather than only at the deadline matters: a
    /// campaign left running for the rest of the bound competes with the
    /// concurrently-running test for the host's daemon-spawn capacity, and it is
    /// the OTHER test whose cold daemon then dies during initialisation.
    ///
    /// The stop terminates the whole proven daemon namespace, not just the
    /// direct child. Killing only that child leaves the campaign's own
    /// processes running against a temp directory that is about to vanish.
    pub fn run_ah_bounded(&self, args: &[&str], seconds: u64, stop_after: Option<&str>) -> String {
        use std::io::{BufRead, BufReader};
        use std::sync::{Arc, Mutex};

        let mut command = std::process::Command::new(&self.ah);
        command
            .args(args)
            .current_dir(&self.workspace)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        self.configure_command(&mut command);
        let mut child = command.spawn().expect("spawn ah");

        // Drain stdout on its own thread. A child whose pipe fills stops making
        // progress, which would turn "bounded" into "deadlocked".
        let collected = Arc::new(Mutex::new(String::new()));
        let seen_marker = Arc::new(Mutex::new(false));
        let reader_handle = child.stdout.take().map(|out| {
            let collected = Arc::clone(&collected);
            let seen_marker = Arc::clone(&seen_marker);
            let marker = stop_after.map(str::to_string);
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if let Some(marker) = &marker {
                        if line.contains(marker.as_str()) {
                            *seen_marker.lock().expect("marker lock") = true;
                        }
                    }
                    let mut buffer = collected.lock().expect("stdout lock");
                    buffer.push_str(&line);
                    buffer.push('\n');
                }
            })
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        let mut cleanup_error = None;
        loop {
            let stop_now =
                *seen_marker.lock().expect("marker lock") || std::time::Instant::now() >= deadline;
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if stop_now => {
                    if let Err(error) = self.cleanup() {
                        cleanup_error = Some(error);
                        // The direct Child handle remains identity-safe even if
                        // namespace inspection failed. Drop retries the full
                        // ownership-aware cleanup for any descendants.
                        let _ = child.kill();
                    }
                    let _ = child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
                Err(_) => break,
            }
        }

        if let Some(handle) = reader_handle {
            let _ = handle.join();
        }
        let stdout = collected.lock().expect("stdout lock").clone();
        if let Some(error) = cleanup_error {
            panic!("failed to terminate bounded loop-mode namespace: {error:#}");
        }
        stdout
    }

    /// Run `ah <args>` and fail with the upstream request trace when it does
    /// not succeed.
    pub fn run_ah_ok(&self, args: &[&str]) -> String {
        let (stdout, stderr, ok) = self.run_ah(args);
        assert!(
            ok,
            "`ah {}` failed under agent `{}`\n--- stderr ---\n{stderr}\n--- prompts sent \
             upstream ---\n{}\n--- provider log ---\n{}",
            args.join(" "),
            self.agent,
            self.prompt_trace(),
            self.provider_log(),
        );
        stdout
    }

    pub fn read(&self, relative: &str) -> String {
        let path = self.workspace.join(relative);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
    }

    pub fn exists(&self, relative: &str) -> bool {
        self.workspace.join(relative).exists()
    }

    /// The REST base URL the private daemon advertises in its PID file.
    ///
    /// `0.0.0.0` is a bind address, not a destination, so it is dialled as
    /// loopback — the daemon is this test's own and lives on this machine.
    fn daemon_rest_base_url(&self) -> Result<String> {
        let pid_file = self.daemon_pid_file()?;
        let rest = pid_file.rest.context("private daemon PID file has no REST endpoint")?;
        let host = match rest.host.as_str() {
            "0.0.0.0" | "" => "127.0.0.1",
            host => host,
        };
        anyhow::ensure!(
            rest.port != 0,
            "private daemon PID file advertises REST port zero"
        );
        Ok(format!("http://{host}:{}", rest.port))
    }

    fn rest_url(&self, path: &str) -> Result<String> {
        Ok(format!("{}/api/v1{path}", self.daemon_rest_base_url()?))
    }

    /// The tasks this test's runs opened through `ah exec`.
    ///
    /// Identified by the prompt `ah exec` records them under, so a task some
    /// other part of the run created is not mistaken for one.
    pub fn workflow_tasks(&self) -> Vec<WorkflowTask> {
        self.try_workflow_tasks().expect("list this harness's workflow tasks")
    }

    /// Fallible form of [`Self::workflow_tasks`] for lifecycle regression tests.
    pub fn try_workflow_tasks(&self) -> Result<Vec<WorkflowTask>> {
        let body: serde_json::Value = ureq::get(&self.rest_url("/tasks")?)
            .call()
            .context("list the private daemon's tasks")?
            .into_json()
            .context("private daemon task list is JSON")?;

        Ok(body["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|task| {
                let prompt = task["prompt"].as_str()?;
                if !prompt.starts_with("ah exec ") {
                    return None;
                }
                Some(WorkflowTask {
                    id: task["id"].as_str()?.to_string(),
                    status: task["status"].as_str()?.to_string(),
                    prompt: prompt.to_string(),
                })
            })
            .collect())
    }

    /// Bring this test's private daemon up, so a REST call can be made before
    /// any workflow has run.
    ///
    /// The daemon is normally auto-started by the first `ah` command that needs
    /// it, which is fine for every assertion made AFTER a run. A test that has
    /// to set something up in the ledger BEFORE the run under test — an
    /// enclosing session, say — has no such command yet, and reading the PID
    /// file of a daemon nobody started fails with "PID file does not exist".
    ///
    /// `ah session list` is the cheapest command that goes through the daemon
    /// client: it starts nothing of its own and launches no agent. Its exit
    /// status is deliberately ignored — an empty ledger is not an error here,
    /// and what is being waited for is the daemon's REST endpoint, which is
    /// polled for rather than assumed from the command returning.
    pub fn ensure_daemon(&self) {
        if self.daemon_rest_base_url().is_ok() {
            return;
        }
        let (stdout, stderr, _) = self.run_ah(&["session", "list"]);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if self.daemon_rest_base_url().is_ok() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the private daemon never advertised a REST endpoint at {}\n--- ah session list \
                 stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n--- daemon log ---\n{}",
                self.daemon_pid_file_path().display(),
                std::fs::read_to_string(self.daemon_log_file()).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Create a real session row in this test's private daemon and return its
    /// id, to stand in for the session a command runs INSIDE.
    ///
    /// `POST /api/v1/sessions` writes the row and launches nothing, which is
    /// exactly the premise needed: the spawn path refuses a parent that is not a
    /// session (`require_tenant_parent_sessions`), so an invented id would make
    /// every spawn a 404 rather than a parented row. The alternative — running
    /// a whole agent session to own the fan-out — would test the agent launcher
    /// instead of the parentage.
    pub fn create_enclosing_session(&self, prompt: &str) -> String {
        self.ensure_daemon();
        let url = self
            .rest_url("/sessions")
            .expect("the private daemon advertises a REST endpoint in its PID file");
        let created: serde_json::Value = ureq::post(&url)
            .send_json(serde_json::json!({ "prompt": prompt }))
            .expect("create the enclosing session")
            .into_json()
            .expect("the create-session response is JSON");
        created["id"]
            .as_str()
            .or_else(|| created["session_id"].as_str())
            .expect("the create-session response names the new session")
            .to_string()
    }

    /// Every session the private daemon holds for `task_id`, as the DAG route
    /// serves them.
    ///
    /// Read from the DAEMON rather than from the loop's own bookkeeping, which
    /// is the whole point of asking at this layer: a loop that tracked its
    /// children in a local variable would answer correctly about them and tell
    /// a supervising agent nothing.
    pub fn task_sessions(&self, task_id: &str) -> Vec<serde_json::Value> {
        let url = self
            .rest_url(&format!("/tasks/{task_id}/sessions"))
            .expect("the private daemon advertises a REST endpoint in its PID file");
        let body: serde_json::Value = ureq::get(&url)
            .call()
            .expect("list the task's sessions")
            .into_json()
            .expect("the task-sessions response is JSON");
        body["sessions"].as_array().cloned().unwrap_or_default()
    }

    /// Whether the daemon still honours a task-scoped SDK token for `task_id`.
    ///
    /// Mints one the way `ah exec` does — over `POST /tasks/{id}/sdk-token` with
    /// normal REST auth — and puts it to the cheapest SDK route there is. The
    /// answer is decided in the SDK middleware, before any handler runs: a token
    /// whose task has reached a terminal status is refused with 403. Minting
    /// afresh rather than reusing the run's own token is deliberate — the point
    /// is that the *task* is what revokes, so a brand-new credential must be
    /// just as dead as the one the run held.
    pub fn sdk_token_is_honoured(&self, task_id: &str) -> bool {
        let mint_url = self
            .rest_url(&format!("/tasks/{task_id}/sdk-token"))
            .expect("the private daemon advertises a REST endpoint in its PID file");
        let minted: serde_json::Value = ureq::post(&mint_url)
            .send_json(serde_json::json!({}))
            .expect("mint a task-scoped SDK token")
            .into_json()
            .expect("mint response is JSON");
        let token = minted["token"].as_str().expect("a minted token");

        let sdk_url = self
            .rest_url("/sdk")
            .expect("the private daemon advertises a REST endpoint in its PID file");
        match ureq::get(&sdk_url).set("Authorization", &format!("AhSdkToken {token}")).call() {
            Ok(_) => true,
            Err(ureq::Error::Status(403, _)) => false,
            Err(err) => panic!("unexpected reply to an SDK-token probe: {err}"),
        }
    }
}

impl Drop for LoopModeTest {
    /// Stop every process in the private daemon namespace before its paths vanish.
    ///
    /// It was started detached, so dropping the temp root would otherwise
    /// leave one daemon per test running against a directory that no longer
    /// exists — across the full matrix, dozens of them.
    fn drop(&mut self) {
        // Keep the run's upstream traffic when the developer asked for it. The
        // workspace is a temp directory that vanishes with the test, and the
        // request log is the only record of what the agents actually sent — so
        // without an opt-out the evidence for a failure is destroyed by the
        // very cleanup that follows it.
        //
        // Each copy is named by the TEST's own temp root, not by the process id.
        //
        // `nextest` runs each case in its own process, so a pid looked unique —
        // but a full matrix run is ~90 short-lived processes and Windows recycles
        // pids aggressively, so two cases for the same agent collided on one
        // file name and the second copy overwrote the first. That is how a run
        // produced 87 evidence files for 88 test instances, and it is why a file
        // could appear to hold two campaigns: the surviving copy was a different
        // case's log than the one being read. `ipc_id` is the temp directory's
        // own name, which is unique for the lifetime of the run.
        if let Some(dir) = std::env::var_os("AH_LOOP_MODES_EVIDENCE_DIR") {
            let dir = PathBuf::from(dir);
            if std::fs::create_dir_all(&dir).is_ok() {
                let name = format!("{}-{}.jsonl", self.agent, self.ipc_id);
                let _ = std::fs::copy(self.proxy.request_log_path(), dir.join(name));
            }
        }

        if let Err(error) = self.daemon_process.terminate() {
            // Drop must keep attempting cleanup during panic unwinding. A
            // second panic here would abort the test process before other
            // harness guards get their turn, so preserve the failure in this
            // harness's private full log instead.
            let message = format!(
                "loop-mode namespace cleanup failed for pid_file={} control_socket={}: {error:#}\n",
                self.daemon_pid_file.display(),
                self.daemon_control_socket.display()
            );
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.daemon_log_file)
                .and_then(|mut log| {
                    use std::io::Write as _;
                    log.write_all(message.as_bytes())
                });
            // A process may still need these paths for the suite-owner cleanup
            // fallback. Never remove the namespace after failed quiescence.
            if let Some(root) = self.root.take() {
                let _ = root.keep();
            }
            if !std::thread::panicking() {
                let size = std::fs::metadata(&self.daemon_log_file)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0);
                panic!(
                    "loop-mode namespace cleanup failed; log={} size={size} bytes",
                    self.daemon_log_file.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every agent the matrix names can be pinned at the mock provider.
    ///
    /// This is the hermeticity fence in its testable form: a case may only run
    /// an agent whose traffic the harness knows how to redirect, so a new agent
    /// added to `SUPPORTED_AGENTS` without a pinning entry fails HERE rather
    /// than by quietly reaching a real provider.
    #[test]
    fn every_supported_agent_can_be_pinned_at_the_mock_provider() {
        for agent in SUPPORTED_AGENTS {
            let env = provider_pinning_env(agent, "http://127.0.0.1:9/v1");
            assert!(
                !env.is_empty(),
                "`{agent}` has no provider override; it cannot be run hermetically"
            );
            assert!(
                env.iter().any(|(_, value)| value == "http://127.0.0.1:9/v1"),
                "`{agent}`'s override does not carry the endpoint: {env:?}"
            );
            assert!(
                env.iter().any(|(_, value)| value == PLACEHOLDER_LLM_API_KEY),
                "`{agent}`'s override does not replace the developer's credential: {env:?}"
            );
        }
    }

    /// An agent with no known override is REFUSED rather than run unpinned.
    #[test]
    fn an_agent_with_no_known_override_cannot_be_pinned() {
        assert!(provider_pinning_env("some-new-agent", "http://127.0.0.1:9/v1").is_empty());
    }

    /// The pinning covers the variables each agent actually reads.
    ///
    /// Transcribed from `parallel_query::agent_llm_env` and
    /// `crates/ah-agents/src/<agent>.rs`. A variable that stops matching there
    /// shows up as a test that suddenly reaches a real endpoint, which is the
    /// failure this list exists to make loud.
    #[test]
    fn each_agents_own_base_url_variable_is_the_one_that_is_pinned() {
        let names = |agent: &str| -> Vec<String> {
            provider_pinning_env(agent, "http://x")
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        };
        assert!(names("claude").contains(&"ANTHROPIC_BASE_URL".to_string()));
        assert!(names("codex").contains(&"OPENAI_BASE_URL".to_string()));
        assert!(names("codex").contains(&"CODEX_API_BASE".to_string()));
        assert!(names("copilot").contains(&"COPILOT_PROVIDER_BASE_URL".to_string()));
        assert!(names("gemini").contains(&"GOOGLE_GEMINI_BASE_URL".to_string()));
        assert!(names("amp").contains(&"AMP_URL".to_string()));
    }

    /// EVERY credential an agent would accept is displaced, not just its
    /// primary one.
    ///
    /// The second half of the fence is "an agent that ignored its base-URL
    /// override cannot authenticate against the real endpoint either", and an
    /// agent that accepts two credentials only has to be handed one real one.
    /// Claude Code takes a subscription token from `ANTHROPIC_AUTH_TOKEN` or
    /// `CLAUDE_CODE_OAUTH_TOKEN` INSTEAD of an API key — `claude setup-token`
    /// exports the latter — so a developer with a subscription was fully
    /// authenticated at the real endpoint while `ANTHROPIC_API_KEY` held a
    /// placeholder. Asserted by name because the failure is silent: the run
    /// succeeds, against the wrong provider, on someone's real plan.
    #[test]
    fn every_credential_an_agent_would_accept_is_displaced_by_the_placeholder() {
        let names = |agent: &str| -> Vec<String> {
            provider_pinning_env(agent, "http://x")
                .into_iter()
                .filter(|(_, value)| value == PLACEHOLDER_LLM_API_KEY)
                .map(|(name, _)| name)
                .collect()
        };
        for alias in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert!(
                names("claude").contains(&alias.to_string()),
                "`claude` accepts {alias} as a credential, so the placeholder must displace it: \
                 {:?}",
                names("claude")
            );
        }
        for alias in ["GEMINI_API_KEY", "GOOGLE_API_KEY"] {
            assert!(
                names("gemini").contains(&alias.to_string()),
                "`gemini` accepts {alias} as a credential: {:?}",
                names("gemini")
            );
        }
    }

    /// A missing agent binary is reported as a SKIP reason, not as a fallback.
    #[test]
    fn a_missing_agent_binary_names_itself_in_the_skip_reason() {
        let reason = Unavailable::AgentBinary("amp".to_string()).reason();
        assert!(reason.contains("amp"), "{reason}");
        assert!(reason.contains("not installed"), "{reason}");
    }

    /// A relocated Cargo target remains discoverable, while an explicit
    /// override is authoritative and must name a real executable file.
    #[test]
    fn scripted_agent_resolves_relocated_target_and_rejects_invalid_override() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();

        // Exercise the test runner's workspace-relative CARGO_TARGET_DIR
        // contract. The old resolver probed <workspace>/target and could not
        // find this artifact.
        let target_dir = ah_test_paths::resolve_target_dir(
            Some(OsStr::new("build/relocated-target")),
            &workspace,
        );
        let profile_dir = target_dir.join("debug");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let relocated = profile_dir.join(ah_test_paths::executable_file_name("scripted-agent"));
        std::fs::copy(std::env::current_exe().unwrap(), &relocated).unwrap();
        assert_eq!(
            resolve_scripted_agent_binary(None, None, &target_dir),
            Some(relocated.clone())
        );

        let explicit_dir = tmp.path().join("explicit");
        std::fs::create_dir(&explicit_dir).unwrap();
        let explicit = explicit_dir.join(ah_test_paths::executable_file_name("scripted-agent"));
        std::fs::copy(std::env::current_exe().unwrap(), &explicit).unwrap();
        assert_eq!(
            resolve_scripted_agent_binary(Some(explicit.as_os_str()), None, &target_dir),
            Some(explicit)
        );

        let invalid_override = tmp.path().join("directory-is-not-an-executable");
        std::fs::create_dir(&invalid_override).unwrap();
        assert_eq!(
            resolve_scripted_agent_binary(Some(invalid_override.as_os_str()), None, &target_dir),
            None,
            "an invalid explicit override must not fall through to another artifact"
        );
    }

    /// A stale artifact under the workspace default target must not shadow the
    /// executable from Cargo's configured target directory.
    #[test]
    fn relocated_ah_precedes_stale_default_target_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();

        let file_name = ah_test_paths::executable_file_name("ah");
        let stale_dir = workspace.join("target").join("debug");
        std::fs::create_dir_all(&stale_dir).unwrap();
        let stale = stale_dir.join(&file_name);
        std::fs::copy(std::env::current_exe().unwrap(), &stale).unwrap();

        let target_dir =
            ah_test_paths::resolve_target_dir(Some(OsStr::new("build/current-target")), &workspace);
        let current_dir = target_dir.join("debug");
        std::fs::create_dir_all(&current_dir).unwrap();
        let current = current_dir.join(file_name);
        std::fs::copy(std::env::current_exe().unwrap(), &current).unwrap();

        assert_eq!(
            resolve_harness_binary("ah", None, None, &target_dir, Some(&stale)),
            Some(current)
        );
    }

    /// The loop proxy follows the harness resolver's complete precedence
    /// contract and never revives a stale default-target artifact.
    #[test]
    fn proxy_resolver_prefers_explicit_cargo_and_relocated_target_in_order() {
        fn proxy_fixture(directory: &Path) -> PathBuf {
            std::fs::create_dir_all(directory).unwrap();
            let path = directory.join(ah_test_paths::executable_file_name("llm-api-proxy"));
            std::fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
            path
        }

        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();

        let stale = proxy_fixture(&workspace.join("target").join("debug"));
        let target_dir =
            ah_test_paths::resolve_target_dir(Some(OsStr::new("build/current-target")), &workspace);
        let current = proxy_fixture(&target_dir.join("debug"));

        assert_eq!(
            proxy::resolve_proxy_binary(None, None, &target_dir, Some(&stale)),
            Some(current.clone()),
            "the configured target artifact must precede a stale fallback"
        );

        let cargo_binary = proxy_fixture(&tmp.path().join("cargo-bin"));
        assert_eq!(
            proxy::resolve_proxy_binary(
                None,
                Some(cargo_binary.as_os_str()),
                &target_dir,
                Some(&stale),
            ),
            Some(cargo_binary.clone()),
            "Cargo's binary pointer must precede target and PATH candidates"
        );

        let explicit = proxy_fixture(&tmp.path().join("explicit"));
        assert_eq!(
            proxy::resolve_proxy_binary(
                Some(explicit.as_os_str()),
                Some(cargo_binary.as_os_str()),
                &target_dir,
                Some(&stale),
            ),
            Some(explicit),
            "a valid explicit override must be authoritative"
        );

        let invalid_override = tmp.path().join("invalid-override-directory");
        std::fs::create_dir(&invalid_override).unwrap();
        assert_eq!(
            proxy::resolve_proxy_binary(
                Some(invalid_override.as_os_str()),
                Some(cargo_binary.as_os_str()),
                &target_dir,
                Some(&stale),
            ),
            None,
            "an invalid explicit override must not fall through"
        );
    }
}
