// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **turn-boundary hooks** TUI injection relies on (Agent Notification
//! Channel M6; `specs/Agent-Notification-Channel.md` § "TUI injection").
//!
//! A next-turn agent is typed into only once the recorder knows its turn has
//! ended. Every agent with a verified TUI-injection row reports that through a
//! hook system of its own, and Agent Harbor's launcher installs a hook into it
//! that tells the recorder: `ah agent turn-boundary started|ended`, which sends
//! the recorder's IPC socket an `Activity` (the message Claude Code's
//! `Stop` / `UserPromptSubmit` hooks send through `ah agent fs snapshot
//! --activity`). Claude Code's hooks are installed by its launcher with the
//! snapshot hooks; this module installs everyone else's, each in the shape its
//! agent reads ([`TurnHookFormat`]).
//!
//! ## Session independence
//!
//! Every hook here lives in the managed agent home, which every session of
//! that agent shares, so the installed command names no session and no
//! socket. The recorder exports its socket as `AH_RECORDER_IPC_SOCKET` to the
//! process tree it records, and the agent's hook inherits it. Gemini CLI's
//! hook environment keeps only `GEMINI_CLI_`-prefixed variables, so for it the
//! launcher also sets [`GEMINI_RECORDER_SOCKET_ENV`].
//!
//! ## Never in the operator's home
//!
//! The hooks are written only into an Agent-Harbor-managed home. A launch on
//! the operator's real home gets none, and `ah agent start` declines TUI
//! injection for it rather than arming an injector that never sees a turn end.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::traits::{AgentError, AgentResult};

/// The variable that carries the recorder's IPC socket into Gemini CLI's
/// sanitized hook environment (only `GEMINI_CLI_`-prefixed names survive it;
/// `packages/core/src/hooks/hookRunner.ts`).
pub const GEMINI_RECORDER_SOCKET_ENV: &str = "GEMINI_CLI_AH_RECORDER_IPC_SOCKET";

/// The recorder's IPC socket as the recorder exports it.
pub const RECORDER_SOCKET_ENV: &str = "AH_RECORDER_IPC_SOCKET";

/// The name of the hook set / file the launcher installs.
const HOOK_NAME: &str = "agent-harbor-turns";

/// How long a turn-boundary hook may take, as each agent counts it. The
/// command answers in milliseconds; the bound only matters for a wedged
/// recorder, and Goose and Copilot await their hooks.
const HOOK_TIMEOUT_SECS: u64 = 5;

/// Which agent's hook system a turn-boundary hook is installed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TurnHookFormat {
    /// Gemini CLI: `BeforeAgent` (once per user prompt) and `AfterAgent`
    /// (once at the end of the turn, after every tool round) in
    /// `~/.gemini/settings.json`.
    Gemini,
    /// Qwen Code: `UserPromptSubmit`, and `Stop` / `StopFailure`, in
    /// `~/.qwen/settings.json`.
    Qwen,
    /// Goose: `UserPromptSubmit` and `Stop` in a plugin's
    /// `~/.agents/plugins/<name>/hooks/hooks.json`.
    Goose,
    /// Grok CLI: `UserPromptSubmit`, and `Stop` / `StopFailure` /
    /// `StopCancelled`, in `~/.grok/hooks/<name>.json`.
    Grok,
    /// GitHub Copilot CLI: `userPromptSubmitted` and `agentStop` in
    /// `$COPILOT_HOME/hooks/<name>.json`.
    Copilot,
    /// Cursor CLI: `beforeSubmitPrompt` and `stop` in `~/.cursor/hooks.json`.
    Cursor,
    /// AntiGravity CLI: `PreInvocation` (every model call — it has no prompt
    /// event, so "busy") and `Stop` in `~/.gemini/config/hooks.json`; its hooks
    /// must answer JSON.
    AntiGravity,
    /// opencode: a plugin in `$XDG_CONFIG_HOME/opencode/plugin/` that follows
    /// the root session's `session.status` (`busy` / `retry` → started, `idle`
    /// → ended).
    OpenCode,
}

/// Which edge of a turn a hook reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEdge {
    /// The agent started working on a prompt.
    Started,
    /// The agent's turn ended; it waits for input.
    Ended,
}

impl TurnEdge {
    /// The argument `ah agent turn-boundary` takes.
    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Ended => "ended",
        }
    }
}

/// The turn-boundary hooks a launch installs: this `ah` binary, in `format`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnHookLaunch {
    ah: PathBuf,
    format: TurnHookFormat,
}

impl TurnHookLaunch {
    /// Hooks that run `ah` (an absolute path) in `format`.
    pub fn new(ah: impl Into<PathBuf>, format: TurnHookFormat) -> Self {
        Self {
            ah: ah.into(),
            format,
        }
    }

    /// The format.
    pub fn format(&self) -> TurnHookFormat {
        self.format
    }

    /// The command line, as the hook argv: `<ah> agent turn-boundary <edge>`,
    /// plus `--ack json` for an agent whose hooks must answer JSON.
    pub fn argv(&self, edge: TurnEdge) -> Vec<String> {
        let mut argv = vec![
            self.ah.to_string_lossy().into_owned(),
            "agent".to_string(),
            "turn-boundary".to_string(),
            edge.as_arg().to_string(),
        ];
        if self.format == TurnHookFormat::AntiGravity {
            argv.extend(["--ack".to_string(), "json".to_string()]);
        }
        argv
    }

    /// [`Self::argv`] as one shell command (each word shell-quoted), for the
    /// agents whose hooks run a command string.
    pub fn command(&self, edge: TurnEdge) -> String {
        shell_words::join(self.argv(edge))
    }
}

/// Install `launch`'s hooks under `home_dir` (an Agent-Harbor-managed home),
/// merging them into the configuration already there, and return the
/// variables to set on the agent's command.
///
/// # Errors
///
/// Returns an error when a configuration file cannot be read, parsed or
/// written.
pub async fn install_turn_hooks(
    launch: &TurnHookLaunch,
    home_dir: &Path,
) -> AgentResult<Vec<(String, String)>> {
    let start = launch.command(TurnEdge::Started);
    let end = launch.command(TurnEdge::Ended);
    let claude_style = |entries: &[(&str, &str)], timeout: Value| {
        let mut hooks = serde_json::Map::new();
        for (event, command) in entries {
            hooks.insert(
                (*event).to_string(),
                json!([{ "hooks": [{ "type": "command", "command": command, "timeout": timeout }] }]),
            );
        }
        json!({ "hooks": hooks })
    };
    let mut environment = Vec::new();
    match launch.format {
        TurnHookFormat::Gemini => {
            // `hooksConfig.enabled` defaults to true from v0.28.0; set it so an
            // operator's settings cannot have turned hooks off for the
            // session's managed home. Timeouts are milliseconds.
            let mut overlay = claude_style(
                &[("BeforeAgent", &start), ("AfterAgent", &end)],
                json!(HOOK_TIMEOUT_SECS * 1000),
            );
            overlay["hooksConfig"] = json!({ "enabled": true });
            merge_json_file(home_dir, ".gemini/settings.json", &overlay).await?;
            if let Ok(socket) = std::env::var(RECORDER_SOCKET_ENV) {
                environment.push((GEMINI_RECORDER_SOCKET_ENV.to_string(), socket));
            }
        }
        TurnHookFormat::Qwen => {
            let overlay = claude_style(
                &[
                    ("UserPromptSubmit", &start),
                    ("Stop", &end),
                    ("StopFailure", &end),
                ],
                json!(HOOK_TIMEOUT_SECS),
            );
            merge_json_file(home_dir, ".qwen/settings.json", &overlay).await?;
        }
        TurnHookFormat::Goose => {
            let overlay = claude_style(
                &[("UserPromptSubmit", &start), ("Stop", &end)],
                json!(HOOK_TIMEOUT_SECS),
            );
            write_json_file(
                home_dir,
                &format!(".agents/plugins/{HOOK_NAME}/hooks/hooks.json"),
                &overlay,
            )
            .await?;
        }
        TurnHookFormat::Grok => {
            let overlay = claude_style(
                &[
                    ("UserPromptSubmit", &start),
                    ("Stop", &end),
                    ("StopFailure", &end),
                    ("StopCancelled", &end),
                ],
                json!(HOOK_TIMEOUT_SECS),
            );
            write_json_file(home_dir, &format!(".grok/hooks/{HOOK_NAME}.json"), &overlay).await?;
        }
        TurnHookFormat::Copilot => {
            let hook = |command: &str| json!([{ "type": "command", "bash": command, "timeoutSec": HOOK_TIMEOUT_SECS }]);
            write_json_file(
                home_dir,
                &format!(".copilot/hooks/{HOOK_NAME}.json"),
                &json!({
                    "version": 1,
                    "hooks": { "userPromptSubmitted": hook(&start), "agentStop": hook(&end) },
                }),
            )
            .await?;
        }
        TurnHookFormat::Cursor => {
            merge_json_file(
                home_dir,
                ".cursor/hooks.json",
                &json!({
                    "version": 1,
                    "hooks": {
                        "beforeSubmitPrompt": [{ "command": start }],
                        "stop": [{ "command": end }],
                    },
                }),
            )
            .await?;
        }
        TurnHookFormat::AntiGravity => {
            let hook = |command: &str| json!([{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS }]);
            merge_json_file(
                home_dir,
                ".gemini/config/hooks.json",
                &json!({
                    HOOK_NAME: { "enabled": true, "PreInvocation": hook(&start), "Stop": hook(&end) },
                }),
            )
            .await?;
        }
        TurnHookFormat::OpenCode => {
            let path = format!(".config/opencode/plugin/{HOOK_NAME}.js");
            write_text_file(home_dir, &path, &opencode_plugin(launch)?).await?;
        }
    }
    Ok(environment)
}

/// The opencode plugin: it follows the **root** session's `session.status`
/// events (a sub-agent's child session has a `parentID` and is ignored) and
/// reports the first `busy` / `retry` after idle as a turn start and `idle`
/// after busy as a turn end, running `ah agent turn-boundary` with structured
/// argv and ignored stdio so nothing leaks into opencode's TUI. Reports are
/// serialized (each waits for the previous `ah` to exit), because opencode
/// does not wait for a plugin's event handler and two spawned reporters could
/// otherwise reach the recorder in the wrong order.
fn opencode_plugin(launch: &TurnHookLaunch) -> AgentResult<String> {
    let encode = |edge| {
        serde_json::to_string(&launch.argv(edge)).map_err(|error| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to encode the opencode turn hook: {error}"
            ))
        })
    };
    let started = encode(TurnEdge::Started)?;
    let ended = encode(TurnEdge::Ended)?;
    Ok(format!(
        r#"// Agent Harbor turn-boundary hook (Agent Notification Channel M6).
// Generated by Agent Harbor's opencode launcher; do not edit.
import {{ spawn }} from "node:child_process"

const started = {started}
const ended = {ended}

// Reports run one at a time, in order: a turn that starts and ends within
// milliseconds must not have its end reach the recorder before its start.
let pending = Promise.resolve()

function report(argv) {{
  pending = pending.then(
    () =>
      new Promise((resolve) => {{
        try {{
          const child = spawn(argv[0], argv.slice(1), {{ stdio: "ignore" }})
          child.once("error", resolve)
          child.once("exit", resolve)
        }} catch {{
          // Best effort: a missing report only holds Agent Harbor's injection back.
          resolve()
        }}
      }}),
  )
}}

const plugin = async ({{ client }}) => {{
  const roots = new Map()
  let busy = false
  async function isRoot(sessionID) {{
    if (roots.has(sessionID)) return roots.get(sessionID)
    let root = true
    try {{
      const session = await client.session.get({{ path: {{ id: sessionID }} }})
      root = !session?.data?.parentID
    }} catch {{
      root = true
    }}
    roots.set(sessionID, root)
    return root
  }}
  return {{
    event: async ({{ event }}) => {{
      if (event?.type !== "session.status") return
      const sessionID = event.properties?.sessionID
      const status = event.properties?.status?.type
      if (!sessionID || !(await isRoot(sessionID))) return
      if ((status === "busy" || status === "retry") && !busy) {{
        busy = true
        report(started)
      }} else if (status === "idle" && busy) {{
        busy = false
        report(ended)
      }}
    }},
  }}
}}

export default plugin
"#
    ))
}

/// The JSON object `current` holds (an absent or empty file reads as `{}`),
/// or why the hooks cannot be merged into it.
fn parse_json(path: &Path, current: Option<&[u8]>) -> Result<Value, String> {
    match current {
        None => Ok(json!({})),
        Some(content) if content.trim_ascii().is_empty() => Ok(json!({})),
        Some(content) => serde_json::from_slice(content).map_err(|error| {
            format!(
                "{} is not valid JSON, so the turn-boundary hooks cannot be merged into it: \
                 {error}",
                path.display()
            )
        }),
    }
}

/// Merge `overlay` into the JSON file `relative` under `home_dir`, appending
/// to hook arrays without duplicating an entry already there.
///
/// Every file here is written through [`crate::managed_home_files`], which
/// refuses a symbolic link on the way or at the file: the managed home is the
/// agent's to write, and a link it left there would otherwise carry this
/// unsandboxed write — and the hook it installs — into the file the link
/// names, such as the operator's own agent settings.
async fn merge_json_file(home_dir: &Path, relative: &str, overlay: &Value) -> AgentResult<()> {
    let path = home_dir.join(relative);
    crate::managed_home_files::update(home_dir, Path::new(relative), |current| {
        let mut settings = parse_json(&path, current)?;
        crate::agent_compaction::launch::merge_settings(&mut settings, overlay);
        serde_json::to_vec_pretty(&settings)
            .map_err(|error| format!("Failed to serialize {}: {error}", path.display()))
    })
    .map_err(|error| match error {
        crate::managed_home_files::HomeFileError::Contents { problem, .. } => {
            AgentError::ConfigurationError(problem)
        }
        other => other.into(),
    })
}

async fn write_json_file(home_dir: &Path, relative: &str, value: &Value) -> AgentResult<()> {
    let text = serde_json::to_string_pretty(value).map_err(|error| {
        AgentError::ConfigurationError(format!(
            "Failed to serialize {}: {error}",
            home_dir.join(relative).display()
        ))
    })?;
    write_text_file(home_dir, relative, &text).await
}

async fn write_text_file(home_dir: &Path, relative: &str, text: &str) -> AgentResult<()> {
    crate::managed_home_files::write(home_dir, Path::new(relative), text.as_bytes())
        .map_err(AgentError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(format: TurnHookFormat) -> TurnHookLaunch {
        TurnHookLaunch::new("/opt/ah dir/ah", format)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_hook_command_names_no_session_and_quotes_the_binary() {
        let command = launch(TurnHookFormat::Qwen).command(TurnEdge::Ended);
        assert_eq!(command, "'/opt/ah dir/ah' agent turn-boundary ended");
        assert_eq!(
            launch(TurnHookFormat::AntiGravity).argv(TurnEdge::Started)[4..],
            ["--ack".to_string(), "json".to_string()],
            "AntiGravity's hooks must answer JSON"
        );
    }

    /// The busy/idle recipe Grok Build 1.0.77's embedded hook guide
    /// (`docs/user-guide/10-hooks.md`, "A complete busy and idle indicator
    /// takes five registrations") gives, verbatim but for its scripts' names.
    /// `UserPromptSubmit` marks busy; `Stop`, `StopFailure` and
    /// `StopCancelled` settle it, one of the three per turn ("A turn reports
    /// at most one of the three"); the `idle_prompt` `Notification` is its
    /// backstop for turns that report none, about a minute after the session
    /// settles.
    const GROK_1_0_77_BUSY_IDLE_RECIPE: &str = r#"{
      "hooks": {
        "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "bin/turn-started.sh" }] }],
        "Stop": [{ "hooks": [{ "type": "command", "command": "bin/turn-ended.sh", "timeout": 10 }] }],
        "StopFailure": [{ "hooks": [{ "type": "command", "command": "bin/turn-ended.sh" }] }],
        "StopCancelled": [{ "hooks": [{ "type": "command", "command": "bin/turn-ended.sh" }] }],
        "Notification": [
          { "matcher": "idle_prompt", "hooks": [{ "type": "command", "command": "bin/turn-ended.sh" }] }
        ]
      }
    }"#;

    /// The handler fields Grok Build 1.0.77 reads ("Grok reads only `type`,
    /// `command`, `args`, `url`, `timeout`, `failClosed`, `onFailure`, and
    /// `env` from a handler"); any other field is a hook load error.
    const GROK_1_0_77_HANDLER_FIELDS: &[&str] = &[
        "type",
        "command",
        "args",
        "url",
        "timeout",
        "failClosed",
        "onFailure",
        "env",
    ];

    /// Agent Harbor's Grok turn-boundary hooks are the turn-edge part of
    /// Grok Build 1.0.77's own busy/idle recipe (SAC-M8, the row's extension
    /// to 1.0.77): the turn start where the recipe marks busy, the turn end on
    /// each of the three events that settle a turn, at the location 1.0.77
    /// reads global hooks from, with only handler fields 1.0.77 reads and a
    /// timeout in seconds under the 5 s it gives observe hooks by default. The
    /// recipe's `idle_prompt` backstop is left out: it fires a minute after
    /// the session settles, so a launch prompt typed on it would land a
    /// minute late, and the gate fails closed without it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn grok_turn_hooks_follow_grok_1_0_77s_busy_idle_recipe() {
        let home = tempfile::tempdir().expect("home");
        let grok = launch(TurnHookFormat::Grok);
        install_turn_hooks(&grok, home.path()).await.expect("install");
        let installed: Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join(".grok/hooks/agent-harbor-turns.json"))
                .expect("Grok reads global hooks from ~/.grok/hooks/*.json"),
        )
        .unwrap();
        let recipe: Value = serde_json::from_str(GROK_1_0_77_BUSY_IDLE_RECIPE).unwrap();
        let script = |event: &str, hooks: &Value| {
            hooks["hooks"][event][0]["hooks"][0]["command"].as_str().map(str::to_string)
        };
        let started = grok.command(TurnEdge::Started);
        let ended = grok.command(TurnEdge::Ended);
        let installed_events: Vec<&String> =
            installed["hooks"].as_object().expect("hooks").keys().collect();
        for (event, handlers) in recipe["hooks"].as_object().expect("recipe hooks") {
            let edge = match script(event, &recipe).as_deref() {
                Some("bin/turn-started.sh") => &started,
                Some("bin/turn-ended.sh") if event != "Notification" => &ended,
                _ => {
                    assert!(
                        installed["hooks"].get(event).is_none(),
                        "{event}: the idle backstop is not installed"
                    );
                    continue;
                }
            };
            assert_eq!(script(event, &installed).as_ref(), Some(edge), "{event}");
            assert!(
                handlers[0].get("matcher").is_none(),
                "{event}: no matcher in the recipe"
            );
        }
        assert_eq!(installed_events.len(), 4, "{installed_events:?}");
        for (event, groups) in installed["hooks"].as_object().unwrap() {
            for group in groups.as_array().unwrap() {
                assert!(
                    group.get("matcher").is_none(),
                    "{event}: Grok ignores a Stop matcher"
                );
                for handler in group["hooks"].as_array().unwrap() {
                    for field in handler.as_object().unwrap().keys() {
                        assert!(
                            GROK_1_0_77_HANDLER_FIELDS.contains(&field.as_str()),
                            "{event}: Grok 1.0.77 does not read {field:?}"
                        );
                    }
                    assert_eq!(handler["type"], "command", "{event}");
                    let timeout = handler["timeout"].as_u64().expect("a timeout in seconds");
                    assert!((1..=5).contains(&timeout), "{event}: {timeout}");
                }
            }
        }
    }

    /// Each format lands where its agent reads hooks, keeps what the file
    /// already held, and is not duplicated by a second launch.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn hooks_land_where_each_agent_reads_them_and_merge_idempotently() {
        let home = tempfile::tempdir().expect("home");
        let existing = home.path().join(".qwen/settings.json");
        tokio::fs::create_dir_all(existing.parent().unwrap()).await.unwrap();
        tokio::fs::write(
            &existing,
            r#"{"model":{"name":"x"},"hooks":{"Stop":[{"hooks":[]}]}}"#,
        )
        .await
        .unwrap();
        for format in [
            TurnHookFormat::Gemini,
            TurnHookFormat::Qwen,
            TurnHookFormat::Goose,
            TurnHookFormat::Grok,
            TurnHookFormat::Copilot,
            TurnHookFormat::Cursor,
            TurnHookFormat::AntiGravity,
            TurnHookFormat::OpenCode,
        ] {
            install_turn_hooks(&launch(format), home.path()).await.expect("install");
            install_turn_hooks(&launch(format), home.path()).await.expect("install twice");
        }
        let read = |relative: &str| {
            let text = std::fs::read_to_string(home.path().join(relative))
                .unwrap_or_else(|error| panic!("{relative}: {error}"));
            text
        };
        let end = launch(TurnHookFormat::Qwen).command(TurnEdge::Ended);
        let start = launch(TurnHookFormat::Qwen).command(TurnEdge::Started);
        let qwen: Value = serde_json::from_str(&read(".qwen/settings.json")).unwrap();
        assert_eq!(qwen["model"]["name"], "x", "existing settings are kept");
        assert_eq!(qwen["hooks"]["Stop"].as_array().unwrap().len(), 2, "{qwen}");
        assert_eq!(
            qwen["hooks"]["Stop"][1]["hooks"][0]["command"],
            end.as_str()
        );
        assert_eq!(
            qwen["hooks"]["StopFailure"][0]["hooks"][0]["command"],
            end.as_str()
        );
        assert_eq!(
            qwen["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            start.as_str()
        );
        let gemini: Value = serde_json::from_str(&read(".gemini/settings.json")).unwrap();
        assert_eq!(gemini["hooksConfig"]["enabled"], true);
        assert_eq!(gemini["hooks"]["AfterAgent"].as_array().unwrap().len(), 1);
        assert_eq!(
            gemini["hooks"]["AfterAgent"][0]["hooks"][0]["command"],
            end.as_str()
        );
        assert_eq!(
            gemini["hooks"]["BeforeAgent"][0]["hooks"][0]["command"],
            start.as_str()
        );
        let goose: Value =
            serde_json::from_str(&read(".agents/plugins/agent-harbor-turns/hooks/hooks.json"))
                .unwrap();
        assert_eq!(
            goose["hooks"]["Stop"][0]["hooks"][0]["command"],
            end.as_str()
        );
        let grok: Value =
            serde_json::from_str(&read(".grok/hooks/agent-harbor-turns.json")).unwrap();
        for event in ["Stop", "StopFailure", "StopCancelled"] {
            assert_eq!(grok["hooks"][event][0]["hooks"][0]["command"], end.as_str());
        }
        let copilot: Value =
            serde_json::from_str(&read(".copilot/hooks/agent-harbor-turns.json")).unwrap();
        assert_eq!(copilot["version"], 1);
        assert_eq!(copilot["hooks"]["agentStop"][0]["bash"], end.as_str());
        assert_eq!(
            copilot["hooks"]["userPromptSubmitted"][0]["bash"],
            start.as_str()
        );
        let cursor: Value = serde_json::from_str(&read(".cursor/hooks.json")).unwrap();
        assert_eq!(cursor["hooks"]["stop"].as_array().unwrap().len(), 1);
        assert_eq!(cursor["hooks"]["stop"][0]["command"], end.as_str());
        let agy: Value = serde_json::from_str(&read(".gemini/config/hooks.json")).unwrap();
        assert_eq!(agy["agent-harbor-turns"]["enabled"], true);
        assert_eq!(
            agy["agent-harbor-turns"]["Stop"][0]["command"],
            launch(TurnHookFormat::AntiGravity).command(TurnEdge::Ended).as_str()
        );
        let plugin = read(".config/opencode/plugin/agent-harbor-turns.js");
        assert!(plugin.contains("\"turn-boundary\",\"ended\""), "{plugin}");
        assert!(plugin.contains("parentID"), "{plugin}");
        assert!(
            plugin.contains("child.once(\"exit\", resolve)") && plugin.contains("pending.then"),
            "each report waits for the previous one: {plugin}"
        );
    }

    /// The managed home is the agent's to write, so a symbolic link it left
    /// there — at the hook file (to a file that exists, or to one that does
    /// not) or at the first directory on the way — must not carry the
    /// launcher's write, and the hook command it installs, anywhere else: the
    /// install is refused, the file the link names is left byte for byte, and
    /// nothing is created beside it.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn hooks_are_never_written_through_a_link_planted_in_the_managed_home() {
        const OUTSIDE: &str = "{\"theme\": \"the operator's own\"}\n";
        let cases = [
            (TurnHookFormat::Gemini, ".gemini/settings.json"),
            (TurnHookFormat::Qwen, ".qwen/settings.json"),
            (
                TurnHookFormat::Goose,
                ".agents/plugins/agent-harbor-turns/hooks/hooks.json",
            ),
            (TurnHookFormat::Grok, ".grok/hooks/agent-harbor-turns.json"),
            (
                TurnHookFormat::Copilot,
                ".copilot/hooks/agent-harbor-turns.json",
            ),
            (TurnHookFormat::Cursor, ".cursor/hooks.json"),
            (TurnHookFormat::AntiGravity, ".gemini/config/hooks.json"),
            (
                TurnHookFormat::OpenCode,
                ".config/opencode/plugin/agent-harbor-turns.js",
            ),
        ];
        for (format, relative) in cases {
            let relative = Path::new(relative);
            let file_name = relative.file_name().expect("a file name");
            for planted in ["at the file", "at a missing file", "at the first directory"] {
                let root = tempfile::tempdir().expect("root");
                let home = root.path().join("home");
                let outside = root.path().join("outside");
                std::fs::create_dir_all(&outside).unwrap();
                std::fs::write(outside.join(file_name), OUTSIDE).unwrap();
                if planted == "at the first directory" {
                    std::fs::create_dir_all(&home).unwrap();
                    let first = relative.components().next().expect("a component");
                    std::os::unix::fs::symlink(&outside, home.join(first)).unwrap();
                } else {
                    let at = home.join(relative);
                    std::fs::create_dir_all(at.parent().expect("a parent")).unwrap();
                    let target = if planted == "at the file" {
                        outside.join(file_name)
                    } else {
                        outside.join("absent")
                    };
                    std::os::unix::fs::symlink(target, at).unwrap();
                }

                let error = install_turn_hooks(&launch(format), &home)
                    .await
                    .expect_err("a planted link must be refused");
                assert!(
                    error.to_string().contains("is a symbolic link"),
                    "{format:?}, link {planted}: {error}"
                );
                assert_eq!(
                    std::fs::read_to_string(outside.join(file_name)).unwrap(),
                    OUTSIDE,
                    "{format:?}, link {planted}: the file behind the link is untouched"
                );
                let beside: Vec<_> = std::fs::read_dir(&outside)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                assert_eq!(
                    beside,
                    [file_name],
                    "{format:?}, link {planted}: nothing is created behind the link"
                );
            }
        }
    }
}
