# Grok Build CLI — Integration Notes

> Research completed for M0 (2026-06-29). PoC experimentation completed for M1 (2026-06-29). Session file format documented for M4 (2026-06-29). M16 sign-off updates (2026-07-03) fold in completed M17-M20 implementation evidence — see **Session File Format**, **Credentials**, **Monitoring Transport Policy**, and **ACP Mode for Integration Testing** below.

## Overview

Grok Build CLI (`grok`) is xAI's terminal coding agent with an interactive TUI, headless single-turn mode, and Agent Client Protocol (ACP) over stdio. It is **distinct** from the browser Grok chat adapter in Agent Harbor's Electron app (`--service grok` / ask-expert).

- **Website**: <https://x.ai/>
- **Documentation**: Bundled user guide at `~/.grok/docs/user-guide/` (installed with binary); `~/.grok/README.md`
- **Source/GitHub**: **Closed-source** — no public source repository. Binary distributed via nixpkgs (`grok` package) and xAI installers. No `vendor/grok` submodule in Agent Harbor.
- **Version tested**: `grok 0.2.73 (9ff14c43bb)` (2026-06-29)
- **Short description**: Rust-native CLI coding agent with TUI, headless JSON output, session persistence, MCP, hooks, rewind/checkpoint semantics, and ACP stdio for programmatic control.

### Cloud agents (measured 2026-12-15)

The unified CLI (`grok 2.0.21`, whose `--version` line also reports public `1.0.112`) launches a managed cloud agent with `grok cloud send --model <model>`. That session is a Cursor Cloud Agent and runs in the VM recorded in [Cursor-Cloud.md](Cursor-Cloud.md). The 2026-12-15 probe used model `grok-4.7` on a unified X Subscription whose account display is **SuperGrok Heavy**, from `m4`, against private repo `github.com/zah/grok-cloud-hw-probe` (agent `bc-caeb5905-553e-4dbd-995b-f2df9a483a70`, status `FINISHED`). The guest reported KVM full virtualization, hostname `cursor`, Linux 6.12.115+, 4 vCPUs (Xeon family 6 model 143 stepping 8), MemTotal 16,387,312 kB, swap 0, and a 254G ext4 root on `/dev/vdc`. The local ACP path in the rest of this document is a separate surface. The version exercised below is `grok 0.2.73`.

### Vendor / packaging status

| Item                    | Status                                                                                       |
| ----------------------- | -------------------------------------------------------------------------------------------- |
| `vendor/grok` submodule | **Not present** — closed-source CLI-only research path                                       |
| Nix package             | Available as `grok-0.2.73` in nixpkgs (symlinked in dev shell via `~/.nix-profile/bin/grok`) |
| Binary type             | Rust ELF native binary (not Node.js)                                                         |
| Bundled assets          | `~/.grok/docs/`, `~/.grok/bundled/skills/`, `~/.grok/vendor/rg-*` (ripgrep)                  |

---

## Integration Path Decision: ACP-First

**Decision:** Primary Agent Harbor integration uses **ACP via `grok agent stdio`**.

**Rationale:**

1. **Structured protocol** — `updates.jsonl` and ACP `session/update` notifications provide machine-readable tool-call lifecycle events without ANSI/TUI parsing.
2. **Matrix parity** — Matches tier-2 reference agents (OpenCode `acp`, Goose `acp`) in `acp-client-runs-scenario` test infrastructure.
3. **Proxy routing** — `grok agent` subcommand exposes `--cli-chat-proxy-base-url` and `--xai-api-base-url` for LLM API Proxy redirection without disturbing OAuth to `auth.x.ai`.
4. **Recording contract** — ACP handshake + `session/prompt` maps cleanly to scenario-driven E2E tests.
5. **Secondary path** — Native TUI mode (`grok` default) remains supported via session file watcher (`chat_history.jsonl`) and output matcher for harness parity; ACP is preferred for automated matrices.

**ACP launch:**

```bash
grok agent stdio
# With proxy override (also available on `grok agent` parent command):
grok agent --cli-chat-proxy-base-url http://127.0.0.1:18081/v1 stdio
```

**AH mapping:** `acp_binary_name()` → `"grok"`, `acp_args()` → `["agent", "stdio"]`.

---

### Task start-up commands

Grok supports interactive TUI, headless single-turn, and ACP agent modes.

**Interactive / non-interactive control:**

| Mode                        | Invocation                                                  | Notes                               |
| --------------------------- | ----------------------------------------------------------- | ----------------------------------- |
| Interactive TUI (default)   | `grok [PROMPT]`                                             | Full alternate-screen TUI           |
| Inline TUI (less animation) | `grok --no-alt-screen [PROMPT]`                             | Runs inline instead of alt-screen   |
| Headless single-turn        | `grok -p "prompt"` or `grok --single "prompt"`              | Prints response to stdout and exits |
| ACP (programmatic)          | `grok agent stdio`                                          | JSON-RPC over stdin/stdout          |
| Auto-approve tools          | `--always-approve` or `--permission-mode bypassPermissions` | Skips permission prompts            |

**Output format control (headless):**

| Format             | Flag                             | Values                           |
| ------------------ | -------------------------------- | -------------------------------- |
| Plain text         | `--output-format plain`          | Default for headless             |
| JSON at completion | `--output-format json`           | Implied when `--json-schema` set |
| Streaming JSON     | `--output-format streaming-json` | Real-time JSON events            |

**Session resume:**

| Action                         | Flag / command                                                                     |
| ------------------------------ | ---------------------------------------------------------------------------------- |
| Continue most recent (per cwd) | `-c` / `--continue`                                                                |
| Resume by ID                   | `-r <SESSION_ID>` / `--resume <SESSION_ID>`                                        |
| Fork on resume                 | `--fork-session` (with `--resume`/`--continue`)                                    |
| New session with fixed UUID    | `-s <UUID>` / `--session-id <UUID>` (new only; use `--fork-session` when resuming) |
| Restore git state on resume    | `--restore-code`                                                                   |

**Model selection:**

```bash
grok -m grok-composer-2.5-fast "Fix the failing test"
grok agent -m grok-build stdio
grok models   # list available models
```

**Concrete examples:**

```bash
# 1. Interactive TUI with initial prompt
grok "Implement user authentication"

# 2. Headless JSON single-turn (CI / automation)
grok -p "List files in src/" --output-format json --always-approve

# 3. ACP mode for Agent Harbor scenario tests
grok agent --cli-chat-proxy-base-url http://localhost:18081/v1 stdio
```

---

### Support for custom hooks

**Yes** — Grok has first-class lifecycle hooks suitable for [Agent Time Travel](../Agent-Time-Travel.md) integration.

Hooks are shell commands or HTTP endpoints invoked at key session events. Relevant events for per-step automation:

| Event                         | When                  | Blocking?          | AH relevance                     |
| ----------------------------- | --------------------- | ------------------ | -------------------------------- |
| `PreToolUse`                  | Before tool runs      | **Yes** (can deny) | Snapshot trigger before mutation |
| `PostToolUse`                 | After successful tool | No                 | Post-step observation            |
| `Stop`                        | Agent turn ends       | No                 | Turn boundary marker             |
| `SessionStart` / `SessionEnd` | Session lifecycle     | No                 | Session boundary                 |

The full event set (bundled `10-hooks.md`, grok 1.0.77, checked 2026-12-04)
is Claude-shaped: `SessionStart`, `SessionEnd`, `UserPromptSubmit`,
`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionDenied`,
`Notification`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`,
`Stop`, `StopFailure`. The Claude `if` field is unsupported.

**Configuration locations** (merged):

| Scope         | Path                                    | Trust required                   |
| ------------- | --------------------------------------- | -------------------------------- |
| Global        | `~/.grok/hooks/*.json`                  | Yes from 1.0.77 (no in 1.0.52)   |
| Project       | `<project>/.grok/hooks/*.json`          | Yes (`--trust` / `/hooks-trust`) |
| Claude compat | `~/.claude/settings.json` hooks section | Configurable                     |
| Cursor compat | `~/.cursor/hooks.json`                  | Configurable                     |
| Plugin        | Bundled in installed plugins            | Per-plugin                       |

**Hook environment variables** (injected into hook subprocess):

- `GROK_HOOK_EVENT`, `GROK_HOOK_NAME`, `GROK_SESSION_ID`, `GROK_WORKSPACE_ROOT`
- `CLAUDE_PROJECT_DIR` (alias for workspace root, Claude compat)

**Example global hook** (`~/.grok/hooks/snapshot.json`):

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": ".*",
        "hooks": [{ "type": "command", "command": "/usr/local/bin/ah-snapshot-trigger" }]
      }
    ]
  }
}
```

**Notes:** Project hooks require folder trust (`GROK_FOLDER_TRUST` / `[folder_trust]`). From 1.0.77 (its bundled `10-hooks.md`, "Hook Locations"; observed 2026-12-09 in SAC-M8) a folder that is not trusted holds back the user's own hooks too (`~/.grok/hooks/`, `~/.grok/config.toml`, `~/.claude/settings.json`, `~/.cursor/hooks.json`): an interactive launch in a folder not in `~/.grok/trusted_folders.toml` opens the folder-trust dialog first ("Do you trust the contents of this directory?", `Yes, proceed  y`), and Agent Harbor's turn-boundary hooks fire only once it is answered. The store is one `[folders."<path>"]` table per folder (`trusted = true`, `decided_at = <epoch seconds>`) (☐ pending approval, SAC-M8, 2026-12-09). Hook failures are fail-open except explicit `deny` from `PreToolUse`. Full schema in `~/.grok/docs/user-guide/10-hooks.md`.

---

### Path-triggered instruction rules

**Partial.** Grok Build has no rule syntax whose predicate is a path or a directory.

Instruction files (`Agents.md`, `AGENTS.md`, `CLAUDE.md`, and top-level `*.md` under `.grok/rules/`) are loaded as context the model is asked to follow. They are not a gate. At session start Grok reads the instruction files from the git root down to the working directory. A later read outside that set can discover an instruction file in a directory the session touched and read it when it applies. `[paths] extra_rule_dirs` loads top-level `*.md` from absolute directories (and `~/…`) for every session; a relative path loads nothing, and subdirectories are not scanned. None of these are "when path Y or directory Z is entered, read file X".

Hooks are the closest enforcement point, and they do not do that either:

| Mechanism                    | What it matches                          | What it can do                                                                                                                                                                            |
| ---------------------------- | ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PreToolUse` / `PostToolUse` | A tool name or regex, not a path glob    | `PreToolUse` can deny the call. Either event can return `additionalContext`, a note to the model (clipped, and dropped if the tool is denied). The hook does not itself call `read_file`. |
| Hook `if` (Claude-style)     | Unsupported                              | The handler is skipped. An enforced or managed hook still runs.                                                                                                                           |
| Skills                       | The skill description against the prompt | Not the path of the tool call.                                                                                                                                                            |

Hooks fail open: a crash, a timeout, or a non-zero exit does not block the tool, except an explicit `PreToolUse` deny. `PostToolUse` cannot deny; the tool has already run. So a hook can remind the model to read file X, or refuse a call, and it cannot make the read happen.

Documented in `~/.grok/docs/user-guide/12-project-rules.md`, `10-hooks.md`, and `26-config-reference.md` (read 2026-10-29). The empirical sections below were recorded against v0.2.73; this answer follows the user guide shipped with the CLI.

---

### Shorthand instructions and slash commands

**Yes.** Shorthand is a context load or a real command, not macro expansion.

| Kind                | Where it lives                                                                                                                             | Invocation                                                                                                                   |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------- |
| Skill               | `<scope>/.grok/skills/<name>/SKILL.md`, plus `~/.grok/skills/`, `.claude/skills/`, `.cursor/skills/`, `.agents/skills/`, and plugin skills | `user-invocable` defaults to true, so it appears as `/name`. The body is loaded into context. Trailing text is the argument. |
| Legacy command file | Flat `*.md` in `.grok/commands/`, `.claude/commands/`, `~/.grok/commands/`, and plugin `commands/`                                         | `/stem`, same load-into-context behavior.                                                                                    |
| Workflow            | `.grok/workflows/*.js` or `.rhai`                                                                                                          | `/name` launches the workflow. This is a real command, not prompt shorthand.                                                 |

A skill that reuses a built-in name does not replace it. The built-in keeps `/name` and the skill is offered as `/local:name`, `/user:name`, or `/plugin:name`. `/m` is a fixed alias of `/model`, not a user alias. `disable-model-invocation: true` stops the model from auto-invoking the skill. `argument-hint` is autocomplete only. The guide does not document `$ARGUMENTS` substitution, and a shell snippet written in the skill body is literal text, not something the harness executes.

Documented in `08-skills.md`, `04-slash-commands.md`, and `09-plugins.md` (read 2026-10-29).

---

### Subagents, permission modes and the sandbox

Sources: <https://docs.x.ai/build/settings> and the user guide bundled with
grok 1.0.77 (`~/.grok/docs/user-guide/16-subagents.md`,
`22-permissions-and-safety.md`, `18-sandbox.md`, `12-project-rules.md`),
checked 2026-12-04.

- **Instruction files:** `AGENTS.md`/`Agents.md` and
  `CLAUDE.md`/`Claude.md`/`CLAUDE.local.md` from the git root down to the
  working directory; `.grok/rules/*.md`, and through compatibility
  `.claude/rules` and `.cursor/rules`; `$GROK_HOME/rules/`,
  `$GROK_HOME/AGENTS.md` and `~/.claude/rules/` for the user. Which
  `AGENTS.md` files Grok Build loads, and when (the root, a nested one, a
  user-level one), is its `instructions.agents-md` record in
  `crates/ah-scenario-format/src/agent_question/config_facet_records.rs`.
  Loading them at startup requires folder
  trust, and every matching file loads (see
  [Path-triggered instruction rules](#path-triggered-instruction-rules)).
- **Custom agents:** Markdown files in `.grok/agents/` and `~/.grok/agents/`
  with frontmatter `tools`, `model`, `mcpServers`, `mcpInheritance`;
  `--agent <name|path>` selects one and `--agents <JSON>` adds them for one
  run. Built-ins: general-purpose, explore, plan. `--no-subagents` and
  `[subagents] enabled/max_depth` limit them.
- **Personas:** `[subagents.personas.<name>]` in `config.toml`, or
  `.grok/personas/*.toml` (project) and `~/.grok/personas/*.toml` (user),
  applied when a subagent is resolved.
- **Permission modes:** `default`, `acceptEdits`, `auto`, `dontAsk`,
  `bypassPermissions`, `plan` (`--permission-mode`, `--always-approve`,
  `[ui] permission_mode`). Rules `allow`/`ask`/`deny` (`Read(glob)`,
  `Bash(…)`, `MCPTool(server__*)`); deny wins.
- **Sandbox:** `--sandbox off|workspace|devbox|read-only|strict`, plus custom
  profiles in `sandbox.toml` (`extends` a built-in) with a kernel-enforced
  `deny`. Managed `requirements.toml` constrains all of these.
- **Ignore files:** none. `[tools] respect_gitignore` (default false) or
  `GROK_RESPECT_GITIGNORE` makes tools honour `.gitignore`.

---

### Modifying the built-in tool list

**Yes.** Built-in tools and MCP tools are separate lists.

Built-ins (`read_file`, `search_replace`, `grep`, `list_dir`, `run_terminal_command`, and the others the session advertises) are changed with:

| Control                              | Effect                                                                                                                                                                 |
| ------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--tools`                            | Allowlist. A name that is not a built-in grants nothing. Always-on MCP meta-tools stay.                                                                                |
| `--disallowed-tools`                 | Removes those names. `Agent` or `Agent(explore)` blocks subagents. When both flags are set, the denylist wins.                                                         |
| Config feature flags                 | `disable_web_search`, `features.web_fetch`, `features.write_file`, `features.lsp_tools`, `features.image_gen` / `video_gen`, `subagents.enabled`, `workflows.enabled`. |
| Permissions `allow` / `ask` / `deny` | Leaves the tool on the list and gates the call (`Read(glob)`, `Edit(glob)`, `Bash(…)`, `MCPTool(server__*)`). Deny wins.                                               |
| `PreToolUse` deny                    | Blocks that call. Fails open if the hook errors.                                                                                                                       |

`--allowed-tools` and `--disallowedTools` are aliases of the permission flags `--allow` / `--deny`. They do not change the offered tool list. `[toolset.*]` does not add or remove tools.

MCP servers are configured under `[mcp_servers.<name>]` and called through `search_tool` / `use_tool` as `server__tool`. They are not added by `--tools`. Turn one off with `enabled = false`, `grok mcp disable`, `disabled_mcp_servers`, `disabled_mcp_tools`, or an org allow/deny list. `--disallowed-tools CallMcpTool` removes the MCP call tool for that turn.

Documented in `14-headless-mode.md`, `22-permissions-and-safety.md`, `07-mcp-servers.md`, `05-configuration.md`, and `26-config-reference.md` (read 2026-10-29).

---

### How to skip the initial onboarding screens on first launch?

Grok Build v0.2.73 presents several interactive gates on first launch. Agent Harbor
automated matrices must pre-seed credentials and config in an isolated `GROK_HOME`
before spawning the binary. This section documents every observed prompt and the
bypass for each.

#### Interactive prompts on first launch (complete matrix, v0.2.73)

| #   | Prompt / screen               | When it appears                                                         | Blocks automation?                            | Bypass                                                                                                             |
| --- | ----------------------------- | ----------------------------------------------------------------------- | --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| 1   | **OAuth browser login**       | Interactive `grok` with empty `GROK_HOME` and no `XAI_API_KEY`          | Yes (opens browser to `auth.x.ai` / grok.com) | Pre-seed `auth.json`, set `XAI_API_KEY`, or run `grok login --device-auth` once and copy `auth.json`               |
| 2   | **Device-code OAuth**         | Headless `grok -p` or ACP with empty `GROK_HOME`, no credentials        | Yes (prints URL + code, waits on stdin)       | Same as #1 — **config.toml alone does not bypass auth** (M2 verified)                                              |
| 3   | **Welcome screen**            | Interactive `grok` with valid auth, no initial prompt                   | No for headless/ACP; yes for bare TUI         | Launch with initial prompt (`grok "task"`), use `-p` headless, or `grok agent stdio`                               |
| 4   | **Project directory picker**  | First prompt from non-project cwd (`/tmp`, `$HOME`, Desktop, Downloads) | Yes (modal picker)                            | `[hints] project_picker_disabled = true` in `config.toml` or `--cwd` to a project dir                              |
| 5   | **Tool permission prompts**   | Any mode without always-approve when agent runs shell/edit tools        | Yes                                           | `--always-approve` / `--yolo`, `--permission-mode bypassPermissions`, or `[ui] permission_mode = "always-approve"` |
| 6   | **Folder trust dialog**       | Project-scoped hooks/MCP under `<cwd>/.grok/`                           | Yes (trust required)                          | `--trust` flag or pre-trust via managed config                                                                     |
| 7   | **Worktree creation prompts** | `/new` or `/fork` in TUI                                                | Yes (modal)                                   | `[hints] new_session_worktree_mode = "never"`, `fork_worktree_mode = "never"`                                      |
| 8   | **Re-authentication**         | Expired OAuth token                                                     | Yes                                           | Refresh via live provider; for CI copy fresh `auth.json` or use `XAI_API_KEY`                                      |
| 9   | **ACP auth method selection** | `grok agent stdio` `initialize` without `auth.json`                     | Partial (`defaultAuthMethodId: null`)         | Pre-seed `auth.json` → `cached_token` is default (M2 verified)                                                     |
| 10  | **`grok agent --reauth`**     | Explicit `--reauth` on agent subcommand                                 | Yes                                           | Do not pass `--reauth` in automation                                                                               |
| 11  | **TTY requirement**           | Interactive TUI without a controlling terminal                          | Yes (`No such device or address`)             | Use headless `-p` or ACP stdio for CI; not an onboarding screen                                                    |

**Credential precedence** (per bundled `02-authentication.md`): stored session token
in `auth.json` takes precedence over `XAI_API_KEY` when both are present.

#### Minimal synthetic HOME recipe (Agent Harbor)

Agent Harbor maps the session home parent to `$SESSION_HOME`, places Grok state at
`$SESSION_HOME/.grok/`, and sets `GROK_HOME` to that `.grok` directory itself. Test fixture:
`crates/ah-agents/tests/fixtures/grok/config.toml`.

```bash
export SESSION_HOME=/tmp/grok-synthetic-home
export GROK_HOME="$SESSION_HOME/.grok"
mkdir -p "$GROK_HOME"
cp ~/.grok/auth.json "$GROK_HOME/"        # OAuth session (mode 0600)
chmod 600 "$GROK_HOME/auth.json"
cp crates/ah-agents/tests/fixtures/grok/config.toml "$GROK_HOME/config.toml"
```

Minimal `config.toml` (also written by `GrokAgent::prepare_launch()` when absent from an
AH-owned `GROK_HOME`; a `--home-isolation host` launch running in the caller's own `~/.grok`
gets neither this file nor the `--llm-api` model entries, only the `GROK_*_BASE_URL`
variables and `--always-approve`, so nothing outlives the launch there):

```toml
[ui]
permission_mode = "always-approve"
yolo = true

[hints]
project_picker_disabled = true
```

**M2 finding:** `auth.json` alone is sufficient for headless bypass; `config.toml` is
recommended for permission and project-picker guarantees but is not required when
`--always-approve` is passed on the CLI.

#### Environment variables and CLI flags for automation

The launch mode never sets a value (SAC-M11, approval: pending): no launch
mode passes a default turn limit; `--max-turns` is passed only when
`agent-config.max-turns` or the session's `AH_GROK_MAX_TURNS` sets one,
and `--no-subagents` only for `subagent-delegation = false`. Unset, Grok keeps
its own defaults.

| Variable / flag                            | Purpose                                               | AH adapter mapping                                                                       |
| ------------------------------------------ | ----------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| `GROK_HOME`                                | Override config/session directory (default `~/.grok`) | `prepare_launch()` sets to `$home_dir/.grok`                                             |
| `XAI_API_KEY`                              | API-key auth (CI/CD, no browser)                      | `AgentLaunchConfig::api_key` or inherited env                                            |
| `GROK_CLI_CHAT_PROXY_BASE_URL`             | LLM API Proxy override for headless                   | `AgentLaunchConfig::api_server`                                                          |
| `--always-approve` / `--yolo`              | Skip tool permission prompts                          | `AgentLaunchConfig::unrestricted` or non-interactive                                     |
| `--permission-mode bypassPermissions`      | Same as always-approve (CLI alias)                    | Mapped when `unrestricted`                                                               |
| `--no-subagents`                           | Disable subagent spawning                             | Only for `subagent-delegation = false` (SAC-M11)                                         |
| `--max-turns <N>`                          | Turn limit (headless; accepted by the TUI too)        | `agent-config.max-turns` (SAC-M11) or a session's `AH_GROK_MAX_TURNS`; unset: not passed |
| `GROK_MEMORY=0` / `GROK_MEMORY=1`          | Cross-session memory off / on (`--no-memory` unused)  | `auto-memory = false` / `true`; unset: neither                                           |
| `--cwd <DIR>`                              | Working directory (avoids project picker)             | `AgentLaunchConfig::working_dir`                                                         |
| `grok agent --no-leader`                   | Isolated ACP backend (no shared leader.sock)          | ACP launch default in adapter                                                            |
| `grok agent --cli-chat-proxy-base-url`     | Proxy override on ACP parent command                  | `api_server` on ACP path                                                                 |
| `GROK_DEFAULT_SELECTED_PERMISSION`         | Preselect permission row without editing config       | Optional test harness override                                                           |
| `GROK_OIDC_ISSUER` / `GROK_OIDC_CLIENT_ID` | Enterprise SSO                                        | Documented; M18 acquisition                                                              |
| `GROK_AUTH_PROVIDER_COMMAND`               | External auth binary stdout → `auth.json`             | Headless enterprise path                                                                 |

#### Empirical verification (M2, 2026-06-29, v0.2.73)

| Scenario                                      | Command                                         | Human input required?                             | Exit code                  |
| --------------------------------------------- | ----------------------------------------------- | ------------------------------------------------- | -------------------------- |
| Empty `GROK_HOME`, headless                   | `grok -p "…" --always-approve`                  | **Yes** — device-code OAuth URL printed           | 124 (timeout)              |
| `auth.json` only, headless                    | same                                            | **No**                                            | 0                          |
| `auth.json` + minimal `config.toml`, headless | same                                            | **No**                                            | 0 (`seeded-ok`)            |
| Seeded HOME, ACP `initialize`                 | `grok agent --no-leader --always-approve stdio` | **No**                                            | 0 (`cached_token` default) |
| Empty HOME, ACP `initialize`                  | same                                            | **No** for handshake; auth method `grok.com` only | 0                          |
| Invalid `XAI_API_KEY`, empty HOME             | `grok -p "…"`                                   | **No** — API 400 error, not interactive           | 1                          |
| Interactive TUI, no TTY                       | `grok`                                          | N/A — fails immediately                           | 1                          |

Rust verification: `test_grok_prepare_launch_noninteractive` in `crates/ah-agents/src/grok.rs`
(build with `--features grok-build`) asserts command args/env and spawns `grok -p` when
the binary and `~/.grok/auth.json` are available.

---

### Checkpointing (point-in-time restore of chat + filesystem)

Grok provides **`/rewind`** — an official point-in-time restore covering **both chat and filesystem**.

| Question                | Answer                                                                                                  |
| ----------------------- | ------------------------------------------------------------------------------------------------------- |
| Official checkpointing? | **Yes** — `/rewind` command (TUI slash command); headless/API exposure **requires M1 verification**     |
| Scope                   | **Chat + filesystem** — restores file snapshots and truncates conversation                              |
| Granularity             | Per user prompt (one rewind point per prompt)                                                           |
| Storage                 | `rewind_points.jsonl` with `file_snapshots` / `after_snapshots` per `prompt_index`                      |
| Restore semantics       | User selects rewind point → files restored to snapshot state → conversation truncated to that point     |
| Filesystem guarantee    | Documented as actual file restoration from snapshots (not agent reconstruction)                         |
| Limits                  | Changes reverted are lost unless in git; snapshots are largest disk contributor for file-heavy sessions |

**Example `rewind_points.jsonl` entry:**

```json
{
  "prompt_index": 0,
  "created_at": "2026-06-29T12:20:11.718920838Z",
  "file_snapshots": {},
  "after_snapshots": {}
}
```

**Compaction checkpoints** (chat-only, not full filesystem rewind): `compaction_checkpoints/` directory for manual/auto `/compact`.

**AH implementation:** Session forking writes `chat_history.jsonl` plus Grok companion files under `$GROK_HOME/sessions/<encoded-cwd>/<session-uuid>/`, keeps `GROK_HOME` as the Grok home itself, and resumes by passing the UUID to `--resume` rather than passing a `chat_history.jsonl` path. M10/M14 verification covered writer round-trip, production writer registration, REST branch seeding, and AHR checkpoint resume.

---

### Session continuation (conversation resume)

| Feature                 | Mechanism                                                            |
| ----------------------- | -------------------------------------------------------------------- |
| Resume latest (per cwd) | `grok --continue` or `grok -c`                                       |
| Resume specific session | `grok --resume <SESSION_ID>` or `grok -r <SESSION_ID>`               |
| Fork on resume          | `--fork-session` creates new session ID                              |
| TUI picker              | `/resume` slash command                                              |
| CLI session management  | `grok sessions list`, `grok sessions search`, `grok sessions delete` |
| Export                  | `grok export` (Markdown transcript)                                  |
| Import                  | `grok import`                                                        |

**Persisted state:** Conversation (`chat_history.jsonl`, `updates.jsonl`), tool results, plan/TODO state (`plan.json`), rewind snapshots, token usage (`signals.json`), subagent metadata. Git worktree association optional via `--worktree`.

**vs checkpointing:** Resume continues forward from saved state; rewind restores backward to an earlier prompt's file+chat state.

---

## Session File Format (M4, v0.2.73)

> Empirical capture date: 2026-06-29. Full reverse-engineering notes:
> [`docs/research/Grok-Session-File-Format.md`](../../docs/research/Grok-Session-File-Format.md).

### Storage layout

Base directory: **`$GROK_HOME`** if set, else **`~/.grok`**.

```
~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/
  chat_history.jsonl      # model-facing conversation (fusion primary)
  updates.jsonl           # ACP session/update stream (authoritative for resume)
  events.jsonl            # internal telemetry
  summary.json            # session metadata index
  rewind_points.jsonl     # filesystem snapshots for /rewind
  signals.json            # token usage and counters
  plan.json               # TODO/task list (when present)
  system_prompt.txt       # frozen system prompt copy
  prompt_context.json     # prompt assembly metadata
  resources_state.json    # MCP/resource attachment state
  terminal/<toolCallId>.log   # per-shell-call stdout/stderr capture
  subagents/<id>/meta.json    # subagent metadata (parent sessions)
```

**Per-cwd index:** `~/.grok/sessions/session_search.sqlite` (full-text search).

#### Session ID format (UUID v7)

Grok-generated session IDs are **UUID version 7** (time-ordered). Example:

<!-- cspell:disable -->

`019f139d-fb6a-7000-9a7e-c72159670611`

<!-- cspell:enable -->

| Property          | Value                                                                             |
| ----------------- | --------------------------------------------------------------------------------- |
| Version nibble    | `7` (RFC 9562 UUIDv7)                                                             |
| Time ordering     | Lexicographic sort ≈ creation order within a cwd group                            |
| Client override   | `-s` / `--session-id <UUID>` on **new** sessions only (see Resume)                |
| ACP / JSON output | Same ID in `summary.json` `info.id`, `events.jsonl` `session_id`, ACP `sessionId` |

#### CWD encoding scheme

The middle path component is the **URL-encoded absolute working directory**:

<!-- cspell:disable -->

| Original cwd                                    | Encoded directory name                                    |
| ----------------------------------------------- | --------------------------------------------------------- |
| `/home/user/ah/grok-build-support/agent-harbor` | `%2Fhome%2Fuser%2Fah%2Fgrok-build-support%2Fagent-harbor` |
| `/tmp/grok-m2-test-2417548`                     | `%2Ftmp%2Fgrok-m2-test-2417548`                           |

<!-- cspell:enable -->

Rules (bundled `17-sessions.md`, confirmed on disk):

- Each `/` in the absolute path becomes `%2F` (leading slash included).
- If the encoded name exceeds **255 bytes**, Grok uses a **slug + hash** directory and writes a `.cwd` file inside the group recording the original path.
- Sessions are scoped per encoded cwd; `--continue` resumes the latest session **for the current cwd only**.

**Observed path (Linux, 2026-06-29):**

<!-- cspell:disable -->

```
~/.grok/sessions/%2Fhome%2Fuser%2Fah%2Fgrok-build-support%2Fagent-harbor/019f1370-7842-7850-84e5-068818ecf3b7/
```

<!-- cspell:enable -->

### Per-file roles

| File                  | Written by        | AH consumer role                                            | Resume critical? |
| --------------------- | ----------------- | ----------------------------------------------------------- | ---------------- |
| `chat_history.jsonl`  | Grok agent loop   | **Session watcher / EventFusion** — tool_use_id correlation | Yes              |
| `updates.jsonl`       | ACP emitter       | Resume authority; ACP replay; secondary fusion source       | **Primary**      |
| `events.jsonl`        | Telemetry         | Diagnostics only — **no tool_use_id** on tool events        | No               |
| `summary.json`        | Session index     | Title, counts, model, git metadata; fork parent refs        | Yes              |
| `rewind_points.jsonl` | Rewind subsystem  | Filesystem rewind + trim alignment via `prompt_index`       | For `/rewind`    |
| `signals.json`        | Metrics collector | Token/turn counters for usage reporting                     | No               |
| `terminal/*.log`      | Shell tool        | Raw terminal capture keyed by `toolCallId`                  | No               |

Bundled docs state `updates.jsonl` is **authoritative for resume**; `chat_history.jsonl` is the raw model transcript. Agent Harbor's session watcher should prefer `chat_history.jsonl` for `EventFusionBuffer` correlation because it carries stable `tool_calls[].id` / `tool_call_id` pairs.

### `chat_history.jsonl` — field-level schema

Append-only JSONL. One JSON object per line. `chat_format_version: 1` in `summary.json`.

| `type`        | Required fields                            | Optional / notable fields                                     |
| ------------- | ------------------------------------------ | ------------------------------------------------------------- |
| `system`      | `content` (string)                         | First line of every session                                   |
| `user`        | `content` (array of `{type, text}` blocks) | Multiple user lines per turn (metadata + task prompt)         |
| `reasoning`   | `id`, `summary`, `status`                  | `encrypted_content` (provider-encrypted reasoning payload)    |
| `assistant`   | `content`, `model_id`                      | `tool_calls[]`, `model_fingerprint`                           |
| `tool_result` | `tool_call_id`, `content` (string)         | One line per completed tool; follows parent `assistant` batch |

**`assistant.tool_calls[]` element:**

| Field       | Type   | Description                                 |
| ----------- | ------ | ------------------------------------------- |
| `id`        | string | **Fusion key** — full string required       |
| `name`      | string | Tool name (`Read`, `Shell`, `Glob`, …)      |
| `arguments` | string | JSON-encoded arguments (string, not object) |

**Tool ID shape (v0.2.73):**

```
call-<shared-uuid>-composer_call_<suffix>
```

Parallel tools from one assistant message share the `<shared-uuid>` prefix but have distinct `-composer_call_*` suffixes. Example family from session `019f139d-…`:

- `call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_MimB9`
- `call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_n1NXQ`

#### Annotated `chat_history.jsonl` examples (real v0.2.73)

**1. `user` — task prompt**

```jsonl
{
  "type": "user",
  "content": [
    {
      "type": "text",
      "text": "Document the Grok session file format for M4."
    }
  ]
}
```

**2. `reasoning` — thinking block (summary visible; body encrypted)**

```jsonl
{
  "type": "reasoning",
  "id": "rs_dbecf732-c54d-9a8d-87e1-78df2c766c89",
  "summary": [
    {
      "type": "summary_text",
      "text": "The user wants M4 session file format documentation."
    }
  ],
  "encrypted_content": "K41WEz4Y…",
  "status": "completed"
}
```

**3. `assistant` — text + parallel tool calls (fusion IDs assigned here)**

```jsonl
{
  "type": "assistant",
  "content": "I'll start by exploring the workspace.\n",
  "tool_calls": [
    {
      "id": "call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_MimB9",
      "name": "Glob",
      "arguments": "{\"glob_pattern\":\"**/*Grok*\"}"
    },
    {
      "id": "call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_n1NXQ",
      "name": "Shell",
      "arguments": "{\"command\":\"ls ~/.grok/sessions/\",\"description\":\"List sessions\"}"
    }
  ],
  "model_id": "grok-composer-2.5-fast",
  "model_fingerprint": "fp_c72a2afe18"
}
```

**4. `tool_result` — correlated by `tool_call_id`**

```jsonl
{
  "type": "tool_result",
  "tool_call_id": "call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_MimB9",
  "content": "Result of search in '' (total 5 files):\n- ./specs/3rd-Party-Agents/Grok-Build.md\n…"
}
```

**5. `tool_result` — shell output (matches `terminal/<toolCallId>.log`)**

````jsonl
{
  "type": "tool_result",
  "tool_call_id": "call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_n1NXQ",
  "content": "Exit code: 141\n\nCommand output:\n\n```\ntotal 61\n…\n```"
}
````

### `updates.jsonl` — ACP `session/update` schema

Append-only JSONL of ACP notifications. Each line:

| Field       | Type   | Description                                |
| ----------- | ------ | ------------------------------------------ |
| `timestamp` | number | Unix seconds (agent clock)                 |
| `method`    | string | Always `"session/update"` for these events |
| `params`    | object | `sessionId`, `update`, optional `_meta`    |

**`params.update.sessionUpdate` values (observed):**

| `sessionUpdate`       | When emitted          | Fusion relevance                    |
| --------------------- | --------------------- | ----------------------------------- |
| `user_message_chunk`  | User prompt appended  | No tool_use_id                      |
| `agent_thought_chunk` | Reasoning stream      | No tool_use_id                      |
| `agent_message_chunk` | Assistant text stream | No tool_use_id                      |
| `tool_call`           | Tool dispatched       | `toolCallId` = fusion key           |
| `tool_call_update`    | Progress / completion | `toolCallId`; `status`: `completed` |

**Annotated `tool_call` + `tool_call_update` pair (same ID):**

```jsonl
{"timestamp":1782740552,"method":"session/update","params":{"sessionId":"019f139d-fb6a-7000-9a7e-c72159670611","update":{"sessionUpdate":"tool_call","toolCallId":"call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_MimB9","title":"Glob","rawInput":{"glob_pattern":"**/*Grok*"}}}}
{"timestamp":1782740552,"method":"session/update","params":{"sessionId":"019f139d-fb6a-7000-9a7e-c72159670611","update":{"sessionUpdate":"tool_call_update","toolCallId":"call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_MimB9","status":"completed","content":[{"type":"content","content":{"type":"text","text":"found 5 matches"}}]}}}
```

### `events.jsonl` — internal telemetry schema

Append-only JSONL. Useful for latency/permission diagnostics; **not** suitable for `tool_use_id` fusion (`tool_started` / `tool_completed` carry `tool_name` only).

| `type`                 | Key fields                                                |
| ---------------------- | --------------------------------------------------------- |
| `turn_started`         | `session_id`, `turn_number`, `model_id`, `schema_version` |
| `loop_started`         | `loop_index`                                              |
| `phase_changed`        | `phase` (`waiting_for_model`, `streaming_reasoning`, …)   |
| `first_token`          | (timestamp only)                                          |
| `tool_started`         | `tool_name`                                               |
| `permission_requested` | `tool_name`                                               |
| `permission_resolved`  | `tool_name`, `decision`, `wait_ms`                        |
| `tool_completed`       | `tool_name`, `duration_ms`, `outcome`                     |

```jsonl
{"ts":"2026-06-29T13:42:28.505Z","type":"turn_started","session_id":"019f139d-fb6a-7000-9a7e-c72159670611","turn_number":0,"model_id":"grok-composer-2.5-fast","schema_version":"1.0"}
{"ts":"2026-06-29T13:42:32.616Z","type":"tool_completed","tool_name":"Glob","duration_ms":0,"outcome":"success"}
```

### `summary.json` — metadata schema

Single JSON object (atomically replaced; `summary.json.lock` during writes).

| Field                 | Type   | Description                        |
| --------------------- | ------ | ---------------------------------- |
| `info.id`             | string | Session UUID                       |
| `info.cwd`            | string | Absolute workspace path            |
| `session_summary`     | string | Generated / first-prompt title     |
| `created_at`          | string | RFC 3339 creation time             |
| `updated_at`          | string | RFC 3339 last mutation             |
| `num_messages`        | number | Total persisted messages           |
| `num_chat_messages`   | number | Chat-visible message count         |
| `current_model_id`    | string | Active model                       |
| `chat_format_version` | number | Chat schema version (`1` observed) |
| `session_kind`        | string | `"primary"` or `"subagent"`        |
| `git_root_dir`        | string | Detected git root (optional)       |
| `head_commit`         | string | Git HEAD at last update (optional) |
| `sandbox_profile`     | string | e.g. `"off"`                       |

### `rewind_points.jsonl` — checkpoint schema

One rewind point per **user prompt** (`prompt_index`). Used by `/rewind` and Agent Time Travel trim alignment.

| Field             | Type   | Description                                        |
| ----------------- | ------ | -------------------------------------------------- |
| `prompt_index`    | number | 0-based user-prompt index                          |
| `created_at`      | string | RFC 3339 timestamp                                 |
| `file_snapshots`  | object | Map path → `{path, content}` before prompt applied |
| `after_snapshots` | object | Map path → snapshot after prompt side effects      |

Empty snapshots (prompt with no file mutations):

```jsonl
{
  "prompt_index": 0,
  "created_at": "2026-06-29T12:20:11.718920838Z",
  "file_snapshots": {},
  "after_snapshots": {}
}
```

File-heavy sessions store full file contents inline (can be large — session `019f1370-…` rewind file ≈ 139 KB).

### Resume, continue, and fork semantics

| Flag / command               | Behavior (v0.2.73)                                                              |
| ---------------------------- | ------------------------------------------------------------------------------- |
| `-c` / `--continue`          | Resume **most recent** session for **current cwd**; append new turns            |
| `-r <ID>` / `--resume <ID>`  | Resume specific session by UUID; **errors** if ID missing under encoded cwd     |
| `--fork-session`             | With `-r`/`-c`, **copy** history into a **new** session ID instead of appending |
| `-s <UUID>` / `--session-id` | **New session only** — valid UUID, must not already exist; does **not** resume  |
| `-s` + `-r`/`--fork-session` | Optional: supply child UUID when forking                                        |
| `--restore-code`             | Restore git state recorded in `summary.json` on resume                          |
| `/resume`, `/fork` (TUI)     | Interactive picker / fork with optional git worktree                            |

**Anti-overwrite model:** `--session-id` will error if the UUID already exists under the target cwd. Resuming always uses `-r` or `-c`. This matches Claude Code-style preflight semantics (bundled `14-headless-mode.md`).

**Agent Harbor session forking (M10):** fork writer copies `chat_history.jsonl`, `updates.jsonl`, `summary.json`, and aligned `rewind_points.jsonl` into a synthetic `GROK_HOME`, then launches with `--resume <fork-id>` or pre-seeded files.

**AHR import (native, Agent-Session-Supervision.md §7.3):** `ah session resume-ahr --agent grok`
reads the AHR into the generic observed-event timeline, writes `chat_history.jsonl` with the
production `GrokSessionWriter`, and installs it with `GrokSessionStore`
(`crates/ah-agents/src/grok_session/session_store.rs`) under a fresh UUIDv7:

```text
$GROK_HOME/sessions/<url-encoded-cwd>/<session-uuid>/
  chat_history.jsonl
  summary.json
```

Measured on grok 0.2.82 (2026-11-15, the dev shell's binary against the mocked LLM):

- `grok --resume <id>` resumes a session directory that holds `chat_history.jsonl` and
  `summary.json`; without `summary.json` it reports `Session <id> not found locally, restoring
from remote...` and fails offline.
- `summary.json` must name `current_model_id`: without it grok reports `Session does not exist`,
  and the resumed session runs on that model, so a model the configuration does not define is sent
  to xAI's own endpoint. The import stamps the configured `[models] default` of
  `$GROK_HOME/config.toml` (else the history's model).
- The shared index `sessions/session_search.sqlite` is not needed to resume. Grok creates it, and
  adds a row for every session directory, when it starts (`grok sessions search <term>` does
  this offline in an empty home, so it is how the installed binary's schema is read). Schema
  version `3`: tables `meta(key, value)` and `session_docs(session_id, cwd, updated_at, title,
content, content_hash, last_indexed_offset)`, an FTS5 table `session_docs_fts` over title and
  content, and triggers that keep it in step. Grok fills `content` from the user turns of
  `updates.jsonl`, and `last_indexed_offset` is a byte offset into that file.
- The import inserts the new session's row into an existing index of the installed grok's schema
  (title and content from the history's prompts, offset `0`), never changes another row, and
  refuses an index that already names the id. It creates no index.

The resumed command passes the UUID, not the path:

```bash
GROK_HOME=/tmp/ah-grok-home \
GROK_CLI_CHAT_PROXY_BASE_URL=http://127.0.0.1:18081/v1 \
XAI_API_KEY=xai-test-key \
grok --always-approve --resume <session-uuid> -p "Continue from where you left off" --cwd <project>
```

The Grok cell of `test_session_supervision_native_resume_history_matrix` runs this end to end:
the real grok first creates and indexes a session of its own in the same `GROK_HOME`, the
production import installs the AHR beside it (that session's index row must be unchanged), and
the first request of the resumed run must carry the AHR history and not the other session's turn.

### `tool_use_id` extraction for `EventFusionBuffer`

Primary correlation path for [AHR Event Fusion](../AHR-Event-Fusion.md):

```
chat_history.jsonl  →  parse line
  type == "assistant" && tool_calls present
    FOR EACH tool_calls[i]:
      tool_use_id = tool_calls[i].id        # ToolUse event
  type == "tool_result"
    tool_use_id = tool_call_id              # ToolResult event
```

**Secondary confirmation** (ACP path / earlier signal):

```
updates.jsonl  →  params.update.toolCallId
  where sessionUpdate in {"tool_call", "tool_call_update"}
    && status == "completed" (for results)
```

**ID equality invariant (verified M1/M4):**

```
chat_history.tool_calls[].id
  == chat_history.tool_result.tool_call_id
  == updates.jsonl.toolCallId
  == terminal/<toolCallId>.log basename
```

**Watcher pseudocode (Rust):**

```rust
fn tool_use_id_from_chat_line(value: &serde_json::Value) -> Option<Vec<(String, String)>> {
    match value["type"].as_str()? {
        "assistant" => value["tool_calls"]
            .as_array()?
            .iter()
            .filter_map(|tc| {
                Some((tc["id"].as_str()?.to_string(), tc["name"].as_str()?.to_string()))
            })
            .collect(),
        "tool_result" => {
            let id = value["tool_call_id"].as_str()?.to_string();
            vec![(id, "tool_result".into())]
        }
        _ => vec![],
    }
}
```

Do **not** use `events.jsonl` for fusion keys — it lacks per-call IDs.

### Session-file update timing (fusion ordering)

Empirical ordering from session `019f139d-fb6a-7000-9a7e-c72159670611` (v0.2.73):

| Source                | Flush timing                                     | Relative to tool execution                                                       |
| --------------------- | ------------------------------------------------ | -------------------------------------------------------------------------------- |
| `updates.jsonl`       | **Streaming** — per chunk / tool lifecycle event | `tool_call` before run; `tool_call_update` `completed` ≈ tool exit               |
| `events.jsonl`        | **Synchronous** — inline with agent loop         | `tool_started` → `tool_completed` bracket execution                              |
| `chat_history.jsonl`  | **Post-batch** — after assistant turn segment    | `tool_result` lines appended after tools finish; may trail shim snapshot trigger |
| `summary.json`        | **Turn boundary** — counts/timestamps updated    | After chat_history segment flushed                                               |
| `rewind_points.jsonl` | **Per user prompt** — after prompt side effects  | End of prompt handling                                                           |

**Fusion expectation:** treat Grok as **post-tool batch** for `chat_history.jsonl` (similar to Codex). The `EventFusionBuffer` must handle **Case B** (shim snapshot before session file line) more often than Case A. `updates.jsonl` may arrive earlier than `chat_history.jsonl` for the same `toolCallId` — do not double-emit if watching both; prefer `chat_history.jsonl` for `RecAgentEvent` payload text.

### Surgical trim feasibility (session forking)

| Aspect            | Assessment                                                                                                                                                                              |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Format            | JSONL append-only — line-boundary truncation is structurally straightforward                                                                                                            |
| Alignment key     | `tool_calls[].id` / `tool_call_id` pairs in `chat_history.jsonl`                                                                                                                        |
| Coupled files     | Must trim `chat_history.jsonl` + `updates.jsonl` + `rewind_points.jsonl` together at `prompt_index` boundaries                                                                          |
| `summary.json`    | Must rewrite `num_messages`, `num_chat_messages`, `updated_at` after trim                                                                                                               |
| `signals.json`    | Counters become stale after trim — safe to delete or rewrite in forked copy                                                                                                             |
| Resume tolerance  | Verified by M10/M14: Grok writer output parses through the watcher, production forks use the encoded-cwd UUID layout, and AHR checkpoint resume launches with `--resume <session-uuid>` |
| Safer alternative | `--fork-session` native fork copies consistent state without manual trim                                                                                                                |

**Recommended trim invariant:** never leave an `assistant` line with `tool_calls` unless all matching `tool_result` lines (same IDs) are kept, and vice versa. Trim at `prompt_index` boundaries using `rewind_points.jsonl` for filesystem alignment.

---

### Reverse-engineering policy for session formats

Per template policy, M1+ captured sessions at version pin `0.2.73`. M4 documents the schema here and in [`docs/research/Grok-Session-File-Format.md`](../../docs/research/Grok-Session-File-Format.md). M10 validates surgical trim + `--resume` empirically.

---

### How to run the agent with a set of MCP servers?

**Global config:** `~/.grok/config.toml` under `[mcp_servers.<name>]`.

**Project config:** `./.grok/config.toml` (committed, shared with team).

**CLI management:**

```bash
# stdio server
grok mcp add filesystem -- npx -y @modelcontextprotocol/server-filesystem /path/to/dir

# stdio with env
grok mcp add postgres -e DATABASE_URL=postgres://localhost/example_db -- npx -y @modelcontextprotocol/server-postgres

# remote HTTP
grok mcp add --transport http sentry https://mcp.sentry.dev/mcp

# remote with auth header
grok mcp add --transport http api https://mcp.example.com/mcp --header "Authorization: Bearer TOKEN"

# project scope
grok mcp add --scope project github -- npx -y @modelcontextprotocol/server-github

grok mcp list
grok mcp doctor
grok mcp remove <name>
```

**Config TOML example (stdio):**

```toml
[mcp_servers.my-server]
command = "/path/to/server"
args = ["--flag", "value"]
env = { API_KEY = "sk-..." }
enabled = true
startup_timeout_sec = 30
```

**Config TOML example (HTTP):**

```toml
[mcp_servers.remote-api]
url = "https://mcp.example.com/api"
headers = { "Authorization" = "Bearer token" }
```

**Transports:** `stdio` (default), `http`, `sse`.

**Compat imports:** Grok scans Claude (`~/.claude/`) and Cursor MCP configs by default; disable via `[compat.<vendor>]` MCP import flags or the `GROK_CLAUDE_*` / `GROK_CURSOR_*` MCP-enable env vars documented in bundled `05-configuration.md`.

**AH launch:** Pass pre-built `config.toml` into synthetic `GROK_HOME`; no dedicated `--mcp` CLI flag on main `grok` command.

---

### Credentials

**Primary paths:**

| File                  | Purpose                                     |
| --------------------- | ------------------------------------------- |
| `~/.grok/auth.json`   | OAuth/session tokens (mode-dependent keys)  |
| `~/.grok/config.toml` | User settings, MCP servers, model overrides |
| `GROK_HOME`           | Override base directory (default `~/.grok`) |

Agent Harbor adapter paths (relative to synthetic `HOME`):

| Relative path       | Purpose                          |
| ------------------- | -------------------------------- |
| `.grok/auth.json`   | OAuth/OIDC/API session tokens    |
| `.grok/config.toml` | Automation config, MCP, UI hints |

Test fixture: `crates/ah-agents/tests/fixtures/grok/auth.json`.

**Subscription-backed headless credential (AH).** `XAI_API_KEY` is a static, **shareable** key. The
OAuth/OIDC `auth.json` session (below) is treated as a **per-executor lineage** (rotation/reuse
undocumented). AH targets xAI's **official OAuth `grok` CLI**, not the API-key-only community fork.
Cross-agent comparison: [Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md).

#### `auth.json` schema (observed v0.2.73)

Grok stores credentials as a JSON object. File mode is `0600` (user read/write only).

**Top-level shape — provider-scoped OAuth/OIDC entry** (default `grok login --oauth`):

```json
{
  "https://auth.x.ai::<client-id>": {
    "key": "<JWT access token>",
    "auth_mode": "oidc",
    "refresh_token": "<refresh token>",
    "expires_at": "2026-06-30T12:00:00.000Z",
    "create_time": "2026-06-29T12:00:00.000Z",
    "user_id": "<uuid>",
    "email": "user@example.com",
    "first_name": "…",
    "profile_image_asset_id": "…",
    "principal_type": "User",
    "principal_id": "<uuid>",
    "team_id": "<uuid>",
    "coding_data_retention_opt_out": false,
    "oidc_issuer": "https://auth.x.ai",
    "oidc_client_id": "<client-id>"
  }
}
```

| Field                                          | Role                                                         |
| ---------------------------------------------- | ------------------------------------------------------------ |
| Top-level key `https://auth.x.ai::<client-id>` | Provider + OAuth client identity                             |
| `key`                                          | Active bearer access token (sent as `Authorization: Bearer`) |
| `auth_mode`                                    | `oidc` for xAI OAuth; may differ for enterprise IdP entries  |
| `refresh_token`                                | Used for silent OIDC refresh without browser                 |
| `expires_at` / `create_time`                   | RFC 3339 timestamps for token lifetime                       |
| `oidc_issuer` / `oidc_client_id`               | Enterprise/custom OIDC metadata when applicable              |

**Alternate shapes:**

| Shape                    | When used                         | Token field      |
| ------------------------ | --------------------------------- | ---------------- |
| Top-level `api_key`      | API-key mode written to auth file | `api_key`        |
| Top-level `access_token` | External auth provider bare JSON  | `access_token`   |
| Provider entry `api_key` | Per-provider API key storage      | nested `api_key` |

**Refresh and expiry behavior** (bundled `02-authentication.md`):

- Grok refreshes access tokens automatically in the background using `refresh_token` when available.
- Credentials without server-provided expiry fall back to a **30-day** lifetime.
- External auth provider JSON may include `expires_in` (seconds); Grok re-runs the provider command ~5 minutes before expiry (`GROK_AUTH_EARLY_INVALIDATION_SECS`, default 300).
- On **401 Unauthorized**, Grok refreshes credentials and retries the request.
- **Hot reload:** Grok re-reads `auth.json` on the next API call when the file changes externally — no process restart required.

#### Authentication methods

| Method            | Command / env                                       | Notes                                                                            |
| ----------------- | --------------------------------------------------- | -------------------------------------------------------------------------------- |
| OAuth (default)   | `grok login` / `grok login --oauth`                 | Browser flow via `auth.x.ai`; writes provider-scoped `auth.json` entry           |
| Device code       | `grok login --device-auth` (alias `--device-code`)  | Headless/CI; prints URL + code, polls until confirmed                            |
| API key           | `XAI_API_KEY` env                                   | From [console.x.ai](https://console.x.ai); fallback when no active session token |
| OIDC (enterprise) | `GROK_OIDC_ISSUER`, `GROK_OIDC_CLIENT_ID` in config | Custom IdP; tokens stored in `auth.json` with `refresh_token`                    |
| External provider | `GROK_AUTH_PROVIDER_COMMAND`                        | stdout → `auth.json` (`access_token` or bare token string)                       |
| Logout            | `grok logout`                                       | Clears cached credentials                                                        |

**Grok runtime credential resolution order** (per bundled docs, highest first):

1. Per-model `api_key` or `env_key` under `[model.<name>]` in `config.toml`
2. Active session token in `~/.grok/auth.json`
3. `XAI_API_KEY` environment variable

**Agent Harbor `get_user_api_key()` precedence** (adapter discovery, M3):

1. `XAI_API_KEY` environment variable
2. Token fields in `auth.json` (`api_key`, `key`, `access_token` — top-level or provider-scoped)

This differs from Grok runtime precedence intentionally: AH discovery favors explicit API keys for import/health probes while still extracting OAuth bearer tokens from `auth.json`.

#### Credential reload behavior (Fault-Injection matrix)

The vanilla measurement of every pinned version (its own configuration and `auth.json`, `HTTPS_PROXY` routing), method by method, is in [§ Credential switching](#credential-switching); this subsection records the legacy probe.

M18 added `grok` to `scripts/probe_agent_credential_reload.py`,
`just probe-agent-credential-reload-all`, and `just probe-agent-fault-matrix`. The focused probe
seeds `$GROK_HOME/auth.json` with an xAI OAuth bearer in Grok's native provider-entry shape, routes
`cli-chat-proxy.grok.com` and `api.x.ai` through the local transparent backend, rewrites the native
credential file after the first inference request, and records whether post-fault retries use the
primary or alternate credential.

| Property              | Value                                                                                                                                                               |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Reload behavior       | **Cached in memory for active runs** in installed Grok `0.2.73`; do not rely on rewriting `auth.json` to affect post-fault retries                                  |
| Mid-request rewrite   | Verified 2026-07-02 with `just probe-agent-credential-reload grok 90`: 17 backend hits and seven post-fault inference retries reused the primary bearer fingerprint |
| Preferred AH strategy | **Proxy-side auth switching** for in-flight failures; native token refreshes are still preserved in AH-managed homes for later launches                             |
| Auth shape for proxy  | `Authorization: Bearer` with JWT from `auth.json` `key` / `access_token`, or metered API-key mode from `api_key` / `XAI_API_KEY` / `GROK_CODE_XAI_API_KEY`          |
| Billing model         | Subscription OAuth/OIDC preferred; `XAI_API_KEY` is metered API-key mode                                                                                            |
| Subscription protocol | xAI OAuth at `auth.x.ai`; AH preserves OAuth/session bearer mode separately from metered API-key mode                                                               |

#### AH-managed agent homes

Per [Credentials Management §AH-managed agent homes](../Credentials-Management.md#ah-managed-agent-homes-and-subscription-token-refresh), Grok follows the persistent managed-home pattern:

- AH stores native state under `$AH_HOME/agents/grok/` (projected as `$SESSION_HOME/.grok/` with `GROK_HOME` set by the adapter).
- On first launch for an account, AH projects the selected registry credential into `.grok/auth.json` and records a projection marker.
- Token refreshes performed by Grok during a session persist in the managed home; AH re-imports fresher native credentials before subsequent launches and before proxy credential rotation.
- Host `~/.grok/auth.json` is a **source-only** import path (`ah credentials import grok`); AH does not mutate the user's real `~/.grok/` directly.
- `ah credentials add/import/reauth grok` parity is implemented: native `grok login`, API-key acquisition from `XAI_API_KEY` / `GROK_CODE_XAI_API_KEY`, import from `$GROK_HOME/auth.json` or `~/.grok/auth.json`, and browser-profile web re-auth for `grok.com`, `auth.x.ai`, and `x.ai`.

**Other credential-related env vars:**

| Variable                                   | Purpose                                    |
| ------------------------------------------ | ------------------------------------------ |
| `XAI_API_KEY`                              | API key for inference and headless auth    |
| `GROK_OIDC_ISSUER` / `GROK_OIDC_CLIENT_ID` | Enterprise SSO                             |
| `GROK_AUTH_PROVIDER_COMMAND`               | External auth binary                       |
| `GROK_AUTH_EXPIRED`                        | Set when Grok re-runs provider for refresh |
| `GROK_AUTH_EARLY_INVALIDATION_SECS`        | Proactive refresh window (default 300)     |

---

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.grok/auth.json` (the `https://auth.x.ai::<client-id>` entry). **Routing:** `HTTPS_PROXY` + `SSL_CERT_FILE`. **Sessions:** `grok -p` and the TUI. grok sends a parallel title request (`/v1/responses`) and a status-line request beside the turn (`/v1/chat/completions`); the probe answers both and holds the turn's own request.

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/grok.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions        | native-file, 503   | native-file, 401   | native-file, next turn |
| --------------- | ------------------ | ------------------ | ---------------------- |
| 0.2.82          | kept A (4 retries) | B on the 1st retry | not measured           |
| 1.0.44 – 1.0.52 | kept A (4 retries) | B on the 1st retry | kept A                 |

| Versions        | second-session-login, 503 | second-session-login, 401 | second-session-login, next turn | programmatic, 503  | programmatic, 401  | programmatic, next turn | ui-login, 503      | ui-login, 401                                 |
| --------------- | ------------------------- | ------------------------- | ------------------------------- | ------------------ | ------------------ | ----------------------- | ------------------ | --------------------------------------------- |
| 0.2.82          | kept A (4 retries)        | B on the 1st retry        | not measured                    | kept A (4 retries) | B on the 1st retry | not measured            | not measured       | not measured                                  |
| 1.0.46 – 1.0.52 | kept A (4 retries)        | B on the 1st retry        | kept A                          | kept A (4 retries) | B on the 1st retry | kept A                  | kept A (4 retries) | kept A (3 retries), turn failed (refreshed A) |

Measured 2026-10-26.

**What the runs show:**

- No version re-reads `auth.json` for a retry of a `503`, nor for the next turn, whether the file is renamed over or rewritten in place. grok's bundled user guide says it picks up a changed `auth.json` on the next API call; no measured run showed it (Credential-Switching.md Q2).
- A `401` makes grok reload its login; the first retry carries the new account. With the file unchanged (the UI-login runs), the same `401` makes grok refresh the old login.
- **Second-session login** (`grok login --device-auth`): completes against the fake endpoints ("Signed in as …"); the running session then behaves as for a rewritten file.
- **Programmatic** (the documented external auth provider, `GROK_AUTH_PROVIDER_COMMAND`, not vanilla): grok runs it at start and again after a `401`, so the new account is used after a `401` only.
- **UI login** (`/login` while the turn is pending): the sign-in screen opens over the pending turn ("A browser window will open … Paste your token here"); a pasted code did not complete a login against the fake endpoints, so completing it needs a real account.
- grok 0.2.82 (the dev shell's, outside the window) runs headless, but its TUI stops at "A subscription is required" with the probe's fake account, so its next-turn cells are not measured.

**Selected strategy:** Every measured version: **M1′** (rewrite the file, answer `401`) in the pending turn and after; approved by the operator on 2026-10-28 (Credential-Switching.md Q1). Implemented for remote-mode launches on a held `grok login`, on Linux: the shim rewrites the `https://auth.x.ai::<client-id>` entry of the placeholder `auth.json` in the session `GROK_HOME` under grok's own `flock` on `auth.json.lock`, and the proxy answers the pending request with `{"error": {"message": "Your authentication token has expired.", "type": "invalid_request_error", "code": "token_expired"}}` only after the shim acknowledged the write ([Credential-Switching-Shim.md § M1′](Credential-Switching-Shim.md#m1-implemented-2026-10-28-remote-mode)). Checked with the real grok 1.0.52 on 2026-10-28: a `401` to the turn's request was retried with the rewritten login; a `401` to the title request grok sends beside the turn was not (its next title request kept the old login), so the proxy judges a switch on the turn's retry only. Other versions are substituted.

**Needs a real test account:** The browser sign-in of `/login` and `grok login`; whether the documented `auth.json` watcher reacts to a real `grok login` write.

### API Endpoint Overrides (LLM API Proxy)

Grok routes inference through xAI's CLI chat proxy by default. Override for Agent Harbor LLM API Proxy:

| Mechanism               | Flag / env                          | Default                              |
| ----------------------- | ----------------------------------- | ------------------------------------ |
| CLI chat proxy          | `--cli-chat-proxy-base-url <URL>`   | `https://cli-chat-proxy.grok.com/v1` |
| Env (chat proxy)        | `GROK_CLI_CHAT_PROXY_BASE_URL`      | Same as default                      |
| Public xAI API          | `--xai-api-base-url <URL>`          | Production xAI API base              |
| WebSocket (agent relay) | `--grok-ws-url`, `--grok-ws-origin` | For `grok agent headless`            |

**AH adapter mapping:** `--llm-api` → set `GROK_CLI_CHAT_PROXY_BASE_URL` or pass `--cli-chat-proxy-base-url` on `grok agent` invocation.

**Example proxy launch:**

```bash
export GROK_CLI_CHAT_PROXY_BASE_URL="http://127.0.0.1:18081/v1"
grok -p "hello" --output-format json

grok agent --cli-chat-proxy-base-url http://127.0.0.1:18081/v1 stdio
```

#### Scenario proxy API style and tool names

Agent Harbor treats Grok Build as an **OpenAI-compatible** scenario-proxy
client, not as an Anthropic client and not as a Codex alias. The
`acp-client-runs-scenario` harness maps `AgentType::Grok` to `ApiStyle::OpenAi`
and starts `llm-api-proxy test-server --agent-type grok`, which serves the xAI
compatible `/v1/responses`, `/v1/chat/completions`, and `/v1/models` paths under
the configured `/v1` base URL.

Grok-specific behavior still matters at the proxy boundary:

- Production routing defaults to `cli-chat-proxy.grok.com`; `api.x.ai` is the
  public xAI API override path, and `auth.x.ai` OAuth traffic is forwarded
  rather than scenario-played.
- Scenario events map through the Grok tool profile, not the Codex one. Current
  Grok API tool names include `read_file`, `write`, `search_replace`, `grep`,
  `glob`, and `run_terminal_command`.
- The profile also accepts archived/display names such as `Read`, `Write`,
  `Edit`, `Glob`, `Grep`, and `Shell` because native session files and older
  captured requests can use those names. New scenario playback should assert the
  lowercase Grok API names on outbound tool calls.

#### Proxy environment variable mapping (AH adapter)

| AH / test harness variable   | Grok env / flag                                                                               | Scope                                                  | Notes                                                      |
| ---------------------------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------ | ---------------------------------------------------------- |
| `--llm-api http://HOST:PORT` | `GROK_CLI_CHAT_PROXY_BASE_URL=http://HOST:PORT/v1`                                            | Headless (`grok -p`) and any subprocess inheriting env | **Primary test-server path** — confirmed in M1             |
| `--llm-api …` (ACP launch)   | `grok agent --cli-chat-proxy-base-url http://HOST:PORT/v1 stdio`                              | ACP stdio only                                         | Flag lives on `grok agent`, not top-level `grok`           |
| Custom public API backend    | `--xai-api-base-url <URL>` on `grok agent`                                                    | When bypassing cli-chat-proxy                          | Not exercised in M1; default production host is `api.x.ai` |
| Synthetic HOME isolation     | `GROK_HOME=/path/to/synthetic`                                                                | All modes                                              | Redirects `auth.json`, `config.toml`, `sessions/`          |
| API key auth (CI)            | `XAI_API_KEY`                                                                                 | Headless / automation                                  | M1 used OAuth `auth.json` copy; API key path not re-tested |
| Skip permission prompts      | `--always-approve` + `[ui] permission_mode = "always-approve"`                                | Automation                                             | Required for non-interactive matrices                      |
| ACP process isolation        | `grok agent --no-leader`                                                                      | ACP stdio                                              | Avoid shared `~/.grok/leader.sock` backend                 |
| MITM trust (prototype)       | `SSL_CERT_FILE`, `CURL_CA_BUNDLE`, `CODEX_CA_CERTIFICATE` (injected by `raw-tls-mitm-launch`) | Transparent capture only                               | **Not sufficient alone in M1** — see MITM findings         |

### Remote LLM proxy requests

What grok sends through the remote LLM proxy on a held `grok login`, which
the proxy's allowlist must name
([LLM-Request-Capture.md § Remote proxy service](../LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote),
"Path allowlist"). Measured 2026-10-29 with grok 1.0.52 and 1.0.70 (Linux
builds) through the real device relay and `serve-remote`, against the
rotating-provider simulator, in a loopback-only network namespace, and
with grok run directly against local fake backends
(`GROK_CLI_CHAT_PROXY_BASE_URL`, `GROK_XAI_API_BASE_URL`):

| Host                      | Requests                                                                                                                                                                                                                   | When                                                  |
| ------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------- |
| `cli-chat-proxy.grok.com` | `GET /`, `/v1/settings`, `/v1/models`, `/v1/bundle/archive`, `/v1/feedback/config`, `/v1/user`; `POST /v1/responses` (title and, for a Responses-backend model, the turn), `/v1/chat/completions` (the turn), `/v1/traces` | Every session                                         |
| `cli-chat-proxy.grok.com` | `POST /v1/sessions/<id>/signals` (at start, periodically, at exit), `POST /v1/sessions/<id>/turn-deltas` (one per turn)                                                                                                    | Telemetry on                                          |
| `api.x.ai`                | `POST /v1/tokenize-text`, three per session (system prompt, tools, `AGENTS.md`), with the login's bearer                                                                                                                   | Telemetry on (the `session_context_snapshot` event)   |
| `auth.x.ai`               | OpenID discovery and the refresh grant, both answered by the proxy                                                                                                                                                         | A placeholder inside grok's 300-second refresh window |

Telemetry is on when grok's settings say so: `[features] telemetry`,
`GROK_TELEMETRY_ENABLED`, or the account's remote settings. A real
SuperGrok account turns it on; the simulator's settings do not, so the
real-binary checks set `GROK_TELEMETRY_ENABLED=1`. The Mixpanel events go
to `api.mixpanel.com`, which the proxy does not intercept. Until decision
Q100 the proxy refused the three telemetry requests.

How grok 1.0.70 treats the answers (its `unified.jsonl` log and stderr):

- A `403` to the turn's model request is final: `inference_failed
is_retryable=false`, and `grok -p` exits 1 at once with "API error (status
  403 Forbidden): remote_proxy_path_refused" (the body's `error` code).
- A `403` to a session report or to the tokenizer is logged ("Signals
  update rejected (403)", "Failed to send turn delta (non-fatal)",
  "tokenize-text failed status=403") and skipped; the turn completes.
- A model answer with no visible content is retried (`kind=empty_response`,
  up to 15 attempts with growing backoff), which runs for minutes.

🚧 **Open: a macOS hang.** A macOS device on release pin `54db4b6ed`
running grok 1.0.70 (`ah grok
--no-sandbox --working-copy in-place --fs-snapshots disable --home-isolation
host -- -p hi`) hung until it was killed at 300 seconds, with the proxy
logging `remote_proxy_path_refused` for requests on both xAI hosts (the
operator named `cli-chat-proxy.grok.com` and `api.x.ai/v1/tokenize-text`;
the full refused paths were not reported). No Linux run reproduced a hang: with the
refusals in place, grok 1.0.52 and 1.0.70 finished in under a second,
over HTTP/1.1 and HTTP/2, with a project `AGENTS.md` large enough that the
tokenizer request exceeds an HTTP/2 stream window; a refused turn failed
at once. The refusals are therefore not shown to be the cause. Not yet
checked: grok 1.0.70's macOS build (its per-process trust through
`GROK_EXTRA_CA_BUNDLE` has never run on a Mac, coverage table G3), and what
a host-home launch loads from the caller's home (`~/.claude.json` MCP
servers, plugins, skills). The real-binary check
`real_grok_with_telemetry_completes_its_turn_on_a_held_login`
(`crates/llm-api-proxy/tests/remote_grok_session_service.rs`) is the
regression test for the refusals; on a Mac it needs the macOS counterpart
of its namespace gate.

---

### PoC Experimentation (M1, 2026-06-29)

Empirical validation of Grok Build CLI v0.2.73 against Agent Harbor's `llm-api-proxy`
test-server and transparent MITM prototype. Binary: `~/.nix-profile/bin/grok`.
Proxy binary: `target/debug/llm-api-proxy` (built from workspace).

#### Environment and synthetic HOME recipe

Non-interactive launches use an isolated `GROK_HOME` with pre-seeded OAuth and
minimal config (no welcome screen observed when `auth.json` is present):

```bash
export GROK_HOME=/tmp/grok-poc-home
mkdir -p "$GROK_HOME"
cp ~/.grok/auth.json "$GROK_HOME/"          # OAuth session (mode 0600)
chmod 600 "$GROK_HOME/auth.json"
cat > "$GROK_HOME/config.toml" <<'EOF'
[ui]
permission_mode = "always-approve"
yolo = true
[hints]
project_picker_disabled = true
EOF
```

#### 1. LLM API Proxy test-server (explicit base-URL override)

**Start proxy** (scenario-driven mock; use Grok's own OpenAI-compatible tool profile):

```bash
cargo build -p llm-api-proxy
./"${CARGO_TARGET_DIR:-target}"/debug/llm-api-proxy test-server \
  --port 18091 \
  --scenario-file tests/scenarios/basic/simple_text_short.yaml \
  --agent-type grok \
  --agent-version 0.2.73 \
  --request-log /tmp/grok-poc-out/proxy-headless.log \
  --log-body --log-responses
```

**Headless single-turn** (`grok -p`):

```bash
export GROK_HOME=/tmp/grok-poc-home
export GROK_CLI_CHAT_PROXY_BASE_URL=http://127.0.0.1:18091/v1
cd /tmp
grok -p "Reply with exactly: four" \
  --output-format json \
  --always-approve --no-subagents --max-turns 1 --cwd /tmp
```

**Outcome:** Grok **successfully routed all inference to the proxy** (confirmed in
proxy logs). OAuth bearer from `auth.json` was sent as `Authorization: Bearer <JWT>`
with `User-Agent: grok-shell/0.2.73 (linux; x86_64)`.

**Inference paths observed (plaintext proxy logs):**

| Method | Path                                              | `client_format`   | Notes                                                    |
| ------ | ------------------------------------------------- | ----------------- | -------------------------------------------------------- |
| `GET`  | `/v1/models`                                      | —                 | Model discovery on startup                               |
| `POST` | `/v1/responses`                                   | `OpenAIResponses` | Session-title side call before main turn; **SSE stream** |
| `POST` | `/v1/chat/completions`                            | `OpenAI`          | Primary agent loop; **SSE stream** with `stream: true`   |
| `GET`  | `/v1/settings`, `/v1/user`, `/v1/feedback/config` | —                 | Auxiliary; proxy returns unhandled (warnings only)       |

**Provider usage JSON shapes captured:**

OpenAI Responses API (`/v1/responses` SSE `response.completed`):

```json
{
  "input_tokens": 100,
  "input_tokens_details": { "cached_tokens": 0 },
  "output_tokens": 50,
  "output_tokens_details": { "reasoning_tokens": 0 },
  "total_tokens": 150
}
```

OpenAI Chat Completions (`/v1/chat/completions` final SSE chunk):

```json
{
  "completion_tokens": 50,
  "prompt_tokens": 100,
  "input_tokens": 100,
  "output_tokens": 50,
  "input_tokens_details": { "cached_tokens": 0 },
  "output_tokens_details": { "reasoning_tokens": 0 },
  "total_tokens": 150
}
```

**Headless completion gap:** With scenario playback, Grok logged
`Failed to deserialize ResponseStreamEvent from stream: missing field 'object'`
on the proxied `/v1/responses` SSE (`response.created` events from test-server lack
the `object` field Grok expects). **Stdout remained empty** for `--output-format json`
and `plain` within the 90s timeout, although `/v1/chat/completions` chunks were served.
**Mitigation for M2+ matrices:** use ACP mode for E2E, extend proxy Responses-API
SSE to include `object`, or add a Grok-specific scenario/tool profile (M11).

#### 2. ACP stdio against proxy

**Launch:**

```bash
export GROK_HOME=/tmp/grok-poc-home
grok agent --no-leader --always-approve \
  --cli-chat-proxy-base-url http://127.0.0.1:18094/v1 stdio
```

**`initialize` response (excerpt, JSON-RPC on stdout):**

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "protocolVersion": 1,
    "agentCapabilities": {
      "loadSession": true,
      "promptCapabilities": { "image": false, "audio": false, "embeddedContext": true },
      "mcpCapabilities": { "http": true, "sse": true }
    },
    "authMethods": [
      { "id": "cached_token", "description": "Cached token from ~/.grok/auth.json" },
      { "id": "grok.com", "description": "Sign in with Grok" }
    ],
    "_meta": {
      "grokShell": true,
      "defaultAuthMethodId": "cached_token",
      "agentVersion": "0.2.73",
      "currentWorkingDirectory": "/tmp"
    }
  }
}
```

**Unsolicited notifications after `initialize`:** `_x.ai/mcp/servers_updated`,
`skills-reload` results.

**Confirmed:** ACP handshake completes with pre-seeded `auth.json`; no browser OAuth
prompt. Full `session/new` → `session/prompt` flow against scenario proxy was
attempted; prompt completion may block on the same `/v1/responses` SSE mismatch as
headless mode (M7 retest with Grok tool profile).

#### 3. Transparent MITM smoke (`raw-tls-mitm-launch`)

M1 started with the ad-hoc prototype below. M17 completed the production route and smoke harness:
`just test-mitm-grok [ah|mitmproxy-local|mitmproxy-connect]`, `AgentSoftware::Grok`
default routes for `cli-chat-proxy.grok.com` / `api.x.ai`, forward-only `auth.x.ai`, raw
HTTP/1.1 MITM mode for Grok, and AHR `LlmRequest` persistence through the transparent matrix.

```bash
SHIM="${CARGO_TARGET_DIR:-target}"/debug/libah_command_trace_shim.so
cargo build -p ah-command-trace-shim -p llm-api-proxy

./"${CARGO_TARGET_DIR:-target}"/debug/llm-api-proxy raw-tls-mitm-launch \
  --origin 104.18.29.234:443 \
  --out-dir /tmp/grok-mitm-out \
  --route cli-chat-proxy.grok.com=https://cli-chat-proxy.grok.com \
  --shim "$SHIM" \
  --inject-curl-ca --inject-codex-ca --inherit-child-stdio \
  -- env GROK_HOME=/tmp/grok-poc-home \
  grok -p "Say hi in one word" --always-approve --no-subagents --max-turns 1 --cwd /tmp
```

| Mode                                                                          | Result                       | Evidence                                                                                                       |
| ----------------------------------------------------------------------------- | ---------------------------- | -------------------------------------------------------------------------------------------------------------- |
| **Explicit base-URL override** (`GROK_CLI_CHAT_PROXY_BASE_URL`)               | **Success**                  | Proxy logs show `/v1/responses` + `/v1/chat/completions`                                                       |
| **AH integrated MITM** (`raw-tls-mitm-launch` + native shim + curl CA inject) | **Validated by local tests** | M17 transparent matrix records Grok-shaped `LlmRequest` with token usage and full monitoring metadata          |
| **mitmproxy-local / mitmproxy-connect**                                       | **Smoke harness available**  | Developer-operated `just test-mitm-grok [mode]`; live xAI checks remain manual and credential/budget dependent |

**M17 result:** production monitoring may use transparent request capture for Grok when routes,
origins, proxy binary, and shim are available. Explicit base-URL override remains the deterministic
scenario-test path and a graceful fallback; `--no-monitoring` records `event_fusion:
session-files-only` instead of claiming unavailable `LlmRequest` capture.

#### 4. Session file artifacts (real run, v0.2.73)

Captured from live M0 session

<!-- cspell:disable -->

`~/.grok/sessions/%2Fhome%2Fuser%2Fah%2Fgrok-build-support%2Fagent-harbor/019f1370-7842-7850-84e5-068818ecf3b7/`.

<!-- cspell:enable -->

**`chat_history.jsonl` — assistant tool call (fusion key):**

```jsonl
{"type":"assistant","content":"Starting M0 research…\n","tool_calls":[{"id":"call-34116d87-1e40-444a-bd34-fd7f1f1a088d-composer_call_fyBcC","name":"Read","arguments":"{\"path\":\"…/Grok-Build-Integration.milestones.org\"}"}],"model_id":"grok-composer-2.5-fast"}
{"type":"tool_result","tool_call_id":"call-34116d87-1e40-444a-bd34-fd7f1f1a088d-composer_call_fyBcC","content":"#+TITLE: Grok Build CLI Integration Milestones\n…"}
```

**`updates.jsonl` — ACP `session/update` tool_call (same ID):**

```jsonl
{
  "timestamp": 1782737568,
  "method": "session/update",
  "params": {
    "sessionId": "019f1370-7842-7850-84e5-068818ecf3b7",
    "update": {
      "sessionUpdate": "tool_call",
      "toolCallId": "call-34116d87-1e40-444a-bd34-fd7f1f1a088d-composer_call_fyBcC",
      "title": "Read",
      "rawInput": {
        "path": "…/Grok-Build-Integration.milestones.org"
      }
    }
  }
}
```

**`events.jsonl` — internal telemetry:**

```jsonl
{"ts":"2026-06-29T12:52:45.912Z","type":"turn_started","session_id":"019f1370-7842-7850-84e5-068818ecf3b7","turn_number":0,"model_id":"grok-composer-2.5-fast","schema_version":"1.0"}
{"ts":"2026-06-29T12:52:48.125Z","type":"tool_started","tool_name":"Read"}
{"ts":"2026-06-29T12:52:47.156Z","type":"first_token"}
```

**Correlation:** `chat_history.jsonl` `tool_calls[].id` == `updates.jsonl` `toolCallId`
== `chat_history.jsonl` `tool_result.tool_call_id` — suitable for `EventFusionBuffer`
`tool_use_id` correlation.

#### 5. Output-option fallbacks observed

| Requested                                            | Observed behavior                                          | Fallback                                                             |
| ---------------------------------------------------- | ---------------------------------------------------------- | -------------------------------------------------------------------- |
| `grok -p … --output-format json` via scenario proxy  | Empty stdout; stderr shows Responses SSE deserialize error | Historical M1 headless gap; use **ACP stdio** for automated matrices |
| `grok -p … --output-format plain` via scenario proxy | Same SSE error; empty stdout within 90s                    | Prefer **ACP** or live provider for smoke tests                      |
| Interactive TUI with synthetic HOME + `auth.json`    | No welcome/auth prompt                                     | Recipe in §4 above                                                   |
| Headless without `auth.json` or `XAI_API_KEY`        | Device-code OAuth blocks (M2 verified)                     | Pre-seed `auth.json` or valid `XAI_API_KEY`                          |

---

### Monitoring Transport Policy

Per [Monitoring-Transport-Trust-and-Proxy-Research.md](Monitoring-Transport-Trust-and-Proxy-Research.md) and Rust/native agent guidance (Codex-class):

**Production inference hosts (MITM capture targets):**

| Host                      | Role                                                  | MITM policy                                              |
| ------------------------- | ----------------------------------------------------- | -------------------------------------------------------- |
| `cli-chat-proxy.grok.com` | Default CLI inference (chat completions)              | **Capture** — primary production path                    |
| `api.x.ai`                | Public xAI API (custom models / `--xai-api-base-url`) | **Capture** — when custom endpoint used                  |
| `auth.x.ai`               | OAuth login, token refresh                            | **Forward only** — do not MITM; preserve real TLS to IdP |
| `grok.com`                | Telemetry, trace upload (optional)                    | Forward only / out of scope for inference capture        |

**Runtime class:** Rust native binary (like Codex). Do **not** assume `NODE_EXTRA_CA_CERTS`.

**Recommended monitoring modes (priority order):**

1. **Explicit base-URL override** (`GROK_CLI_CHAT_PROXY_BASE_URL` / `--cli-chat-proxy-base-url`) — preferred for test-server and controlled capture; routes inference to LLM API Proxy without touching OAuth.
2. **AH integrated MITM** (`llm-api-proxy raw-tls-mitm-launch`) — production transparent capture for Grok when route/origin discovery and process-scoped trust are available; M17 no-provider tests verify AHR persistence and parser behavior.
3. **mitmproxy-local** / **mitmproxy-connect** — developer-operated smoke-test oracles per `just test-mitm-grok`.

**Trust injection policy (M17):**

| Variable / mechanism               | Policy for Grok                    | Notes                                                    |
| ---------------------------------- | ---------------------------------- | -------------------------------------------------------- |
| `SSL_CERT_FILE` + `CURL_CA_BUNDLE` | Inject for transparent capture     | Rust/native path; paired with native connect redirection |
| `CODEX_CA_CERTIFICATE`             | Do not rely on it                  | Codex-specific compatibility variable                    |
| Native connect-redirection shim    | Use for Grok                       | Grok must not use the Node connect shim                  |
| Raw MITM HTTP/1.1-only mode        | Force for Grok transparent capture | Matches the validated Grok route in launcher tests       |
| `NODE_EXTRA_CA_CERTS`              | Do not inject                      | Grok is not a Node client                                |

**Transport policy table entry (M17/M16):**

```toml
[agent_transport.grok]
monitoring_mode = "transparent_redirect" # production capture when routes/origins are available
proxy_capability = "confirmed"           # explicit GROK_CLI_CHAT_PROXY_BASE_URL remains deterministic
trust_injection = ["openssl_bundle"]     # SSL_CERT_FILE/CURL_CA_BUNDLE; no Node shim
requires_no_proxy = ["localhost", "127.0.0.1", "::1"]
transparent_capture = "raw_tls_mitm_http1_native_redirect"
forward_only_hosts = ["auth.x.ai"]
inference_paths = ["/v1/responses", "/v1/chat/completions", "/v1/models"]
```

**Degraded monitoring:** `ah grok --no-monitoring` → `event_fusion: session-files-only` (session watcher on `chat_history.jsonl` without `LlmRequest` capture).

---

### Agent Harbor Output Options Mapping

| AH Option                     | Grok Native Option                         | Notes                                     |
| ----------------------------- | ------------------------------------------ | ----------------------------------------- |
| `--output-format=text`        | (default) `grok [PROMPT]`                  | Full TUI, alternate screen                |
| `--output-format=basic-text`  | `--no-alt-screen`                          | Inline TUI without alt-screen animations  |
| `--output-format=json`        | `-p PROMPT --output-format json`           | Headless; single-turn                     |
| `--output-format=stream-json` | `-p PROMPT --output-format streaming-json` | Headless streaming                        |
| `--non-interactive`           | `-p` / `--single` or `grok agent stdio`    | Exits after turn (headless) or ACP-driven |
| `--output-flavor=native`      | (native formats above)                     | Default                                   |
| `--output-flavor=ah`          | Normalized by AH layer                     | AH output normalization                   |

**Supported Combinations:**

| Output Format | Output Flavor | Non-Interactive | Supported | Grok Args                                             | Fallback        |
| ------------- | ------------- | --------------- | --------- | ----------------------------------------------------- | --------------- |
| text          | native        | no              | ✓         | `grok [PROMPT]`                                       | —               |
| basic-text    | native        | no              | ~         | `grok --no-alt-screen [PROMPT]`                       | text            |
| json          | native        | yes             | ✓         | `grok -p "..." --output-format json --always-approve` | —               |
| stream-json   | native        | yes             | ✓         | `grok -p "..." --output-format streaming-json`        | json            |
| text          | native        | yes             | ✗         | —                                                     | Use ACP or `-p` |
| \*            | ah            | \*              | ✓         | AH normalization                                      | —               |

**ACP mode output:** When `--acp` requested, AH uses `grok agent stdio`; output format controlled via ACP `session/update` stream, not `--output-format`.

**M1 note:** Headless JSON/plain output against scenario proxy was blocked by OpenAI
Responses API SSE shape mismatch (see PoC §1). ACP stdio is the primary non-TUI
path for automated matrices; M11-M20 coverage uses the Grok scenario/tool profile
and does not depend on headless stdout completion.

---

### Known issues and quirks

- **Closed source** — No vendor submodule; session format may change between `0.2.x` releases without upstream notice.
- **Distinct from browser Grok** — Electron `grok` chat adapter is unrelated; do not reuse browser credential/cookie paths.
- **Rust TLS stack** — Use Grok's native connect-redirection / curl-style CA policy from M17. Do not use Node CA or connect-shim behavior for Grok.
- **Dual inference APIs** — Grok uses both `/v1/responses` (session title, tool_choice) and `/v1/chat/completions` (main loop); proxy/scenario tooling must handle both for headless completion.
- **OAuth isolation** — Must forward `auth.x.ai` untouched; only override inference proxy URL.
- **Session ID semantics** — `--session-id` creates new sessions only; resuming requires `--resume`/`--continue`.
- **Leader process** — `grok agent --leader` shares backend via `~/.grok/leader.sock`; AH should use `--no-leader` or isolated `GROK_HOME` for test isolation.
- **Permission prompts** — Use `--always-approve` in automation; `[ui] permission_mode = "always-approve"` in config.
- **Subagents** — Parent sessions store `subagents/<id>/meta.json`; child sessions are separate session directories.
- **Tool ID format** — IDs embed tool name suffix (`-composer_call_*`, etc.); parser must use full string for fusion correlation.
- **Credential reload** — Installed Grok `0.2.73` cached the OAuth bearer across transparent post-fault retries after `auth.json` rewrite; active-run recovery must use proxy-side auth switching.
- **Nix availability is pin-dependent** — M15 adds `pkgs.grok` when the active
  nixpkgs exposes it, with a `grok-install-note` devshell hook documenting the
  user-profile/newer-nixpkgs fallback when the current pin lacks `pkgs.grok`.

---

## ACP Mode for Integration Testing

Grok implements the Agent Client Protocol over stdio via `grok agent stdio`.

**Observed ACP surface (from `updates.jsonl`):**

| Method / event                           | Description                                         |
| ---------------------------------------- | --------------------------------------------------- |
| `session/update` + `user_message_chunk`  | User prompt streaming                               |
| `session/update` + `agent_thought_chunk` | Reasoning blocks                                    |
| `session/update` + `agent_message_chunk` | Assistant text                                      |
| `session/update` + `tool_call`           | Tool invocation (`toolCallId`, `title`, `rawInput`) |
| `session/update` + `tool_call_update`    | Tool progress/completion                            |

**Proxy configuration for ACP:**

```bash
export GROK_CLI_CHAT_PROXY_BASE_URL="http://localhost:18081/v1"
export XAI_API_KEY="test-key"   # or pre-seed auth.json
grok agent stdio
```

**M1 verified methods:** `initialize` (returns `protocolVersion: 1`, `loadSession: true`,
`cached_token` auth), unsolicited `_x.ai/mcp/servers_updated`. Expected for M7:
`session/new`, `session/prompt`, `session/update` notifications (observed on-disk in
`updates.jsonl` from TUI runs). Model listing via ACP `_meta.modelState.availableModels`
returned proxy scenario model (`gpt-3.5-turbo`) when routed through test-server.

---

## Local Run Instructions

```bash
# Version check
grok --version
# grok 0.2.73 (9ff14c43bb)

# Smoke test (requires credentials)
export XAI_API_KEY="xai-..."
grok -p "Reply with exactly: ok" --output-format json --always-approve

# ACP smoke (manual)
grok agent stdio
# Send ACP initialize JSON-RPC on stdin

# Inspect discovered config for cwd
grok inspect

# List sessions
grok sessions list
```

---

## References

- [Grok-Build-Integration.milestones.org](../../milestones/Grok-Build-Integration.milestones.org) — integration campaign
- [Monitoring-Transport-Trust-and-Proxy-Research.md](Monitoring-Transport-Trust-and-Proxy-Research.md) — MITM/trust policy
- [AHR-Event-Fusion.md](../AHR-Event-Fusion.md) — `tool_use_id` correlation requirements
- [OpenCode.md](OpenCode.md) — reference ACP-first integration spec
- [Cursor-Cloud.md](Cursor-Cloud.md) — managed cloud VM shared with Cursor Cloud Agents (live-measured 2026-12-15)
- Bundled docs: `~/.grok/docs/user-guide/{02-authentication,07-mcp-servers,10-hooks,14-headless-mode,17-sessions}.md`
- xAI API keys: <https://console.x.ai>

## Live-upgrade declaration

The per-agent part of [Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](../Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(fields defined in its § Per-agent declarations). "Verified" means observed on
real traffic; "assumption" means not yet observed, to be verified by LU-M5
with the version probe and tests that `RecoveryCapability`
([Agent-Session-Supervision.md §6](../Agent-Session-Supervision.md#6-versioned-recovery-capability-contract))
records for each version range.

| Field              | Declaration                                                                                                                                                                |
| ------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `resume`           | `grok --resume <id>`; the id is the session's UUIDv7 directory under `$GROK_HOME/sessions/` (§ Session continuation). Verified in code (`session_forker.rs`).              |
| `quit`             | assumption: `/exit`.                                                                                                                                                       |
| `idle_prompt`      | assumption.                                                                                                                                                                |
| `turn_end_report`  | `Stop` / `StopFailure` / `StopCancelled` hooks → `ah agent turn-boundary ended` (in code; not observed in this work).                                                      |
| `sub_agent_report` | assumption: none.                                                                                                                                                          |
| `background_store` | assumption: none beyond the process tree.                                                                                                                                  |
| `watcher_classes`  | assumption: as the generic relay rules.                                                                                                                                    |
| `rearm`            | measured on 1.0.70 in the lab: a killed turn left no background process, so nothing was re-armed; the resumed turn is reported as failed with committed tool results kept. |
| `resume_behavior`  | measured on 1.0.70 in the lab (mock LLM): after a checkpoint stop and after a mid-turn stop, grok --resume made no request in 40 to 45 s, so it starts no turn by itself.  |
| `draft`            | assumption: read from the input line on screen.                                                                                                                            |
| `quirks`           | no `AH_GROK_BINARY` override, so the pending-upgrade check resolves it from the search path only.                                                                          |
| `tested_versions`  | 1.0.70 (resume_behavior measured in the lab).                                                                                                                              |

_Amendment (LU-M6 other agents, proposed by the LU-M6 session; awaiting
approval):_ `quit`: the lab quit 1.0.70 at its idle prompt with `Ctrl+q`, a
key and not a typed line (`specs/evidence/live-upgrades-lu-m5/resume-behavior.md`);
`/exit` is not measured. A quit the runner can type is a line submitted with
Enter (Live-Upgrades.md § Per-agent declarations), so Grok declares none to
the runner until a line is measured or the spec admits a key.
