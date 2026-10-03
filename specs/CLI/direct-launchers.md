# AH CLI: Direct Agent Launchers

[← Back to CLI Overview](README.md)

---

## 20) Direct Agent Launchers (`ah codex`, `ah claude`, …)

Top-level commands that launch specific third-party agent software directly with sandbox, recording, and agent configuration handled automatically. Each agent gets its own subcommand. `ah amp` and `ah qwen` are the same class of command as `ah codex`, `ah claude`, `ah gemini`, and the other `ah <agent>` launchers.

These commands handle three responsibilities:

1. **Agent configuration** — selecting the right agent type, model, MCP servers, and passing through extra flags to the underlying agent CLI.
2. **Sandbox setup** — sandbox is **enabled by default** (unlike `ah agent start` where it is opt-in). Use `--no-sandbox` to disable.
3. **Session recording** — the command wraps execution with recording and persists the recording (equivalent to `ah agent record`).

These commands are **not** responsible for workspace snapshot/branch setup — that is handled by the TUI/task system that invokes them. The intent is for the existing `ah agent record "ah agent start ..."` flow to eventually invoke these commands instead, once integration tests verify behavioral parity.

```text
ah <agent> [PROMPT] [OPTIONS] [-- AGENT_ARGS...]

DESCRIPTION
  Launch the specified agent in a sandbox with session recording. Options
  after `--` are passed verbatim to the underlying agent CLI.

SUPPORTED AGENTS
  ah codex       OpenAI Codex
  ah claude      Claude Code
  ah copilot     GitHub Copilot
  ah gemini      Google Gemini
  ah goose       Goose
  ah grok        Grok Build
  ah amp         Sourcegraph Amp
  ah cursor      Cursor CLI (alias: ah cursor-agent, ah cursor-cli)
  ah opencode    OpenCode
  ah qwen        Qwen Code
  ah agy         AntiGravity CLI

GUI-CLASS AGENTS
  ah cursor-gui    Cursor, the desktop editor
  ah antigravity   Antigravity, the desktop agent manager

  These drive an application the operator can see, rather than a child
  process, and so deviate from the launchers above:

  * Sandboxing is UNSUPPORTED, not merely disabled — there is no child
    process to wrap. `--no-sandbox` is implied and `--sandbox-type` errors.
  * The session binds to a NEW window, verified through the accessibility
    tree (`ah desktop`) before any prompt is delivered. A pre-existing
    window on another workspace can never receive the session.
  * `--non-interactive` is unsupported: both launchers require a running
    desktop session.
  * Session recording is limited to what the application exposes; there is
    no PTY to capture.

  `ah cursor-gui` delivers the prompt through Cursor's deeplink, which by
  design only PRE-FILLS the composer and never submits. The submit is
  performed by desktop automation. Prompts the deeplink handler rejects
  silently (any `.env` mention, several exfiltration patterns, and a ~10 kB
  URL cap) are detected up front and typed instead.

  `ah antigravity` creates a conversation through the application's local
  `agentapi`, scoped to a dedicated per-branch project so it can never land
  in a pre-existing project's context.

ARGUMENTS
  PROMPT              Task prompt (optional in interactive mode, required with --non-interactive)

COMMON OPTIONS
  --model <MODEL>         Model to use
  --prompt <TEXT>          Prompt text (alternative to positional PROMPT)
  --acp                   Launch the ACP (Agent Control Protocol) flavour.
                           Supported by: Codex, Claude, Opencode, Goose, Grok.
                           Errors for agents without ACP support.
  --account <NAME>        Credential account for authentication
  --llm-api <ALIAS|URL>   LLM API endpoint: URL, [[llm-provider]] name, or built-in alias
  --llm-api-key <KEY>     API key for custom LLM API
  --non-interactive       Single-turn execution mode
  --cwd <PATH>            Working directory
  --mcp-config <PATH>     Path to MCP configuration file (JSON)
  --detach                Start the agent in a detached child, print its
                           coordinates and return immediately. The printed id is
                           a session id, so the `logs` / `prompt` / `stop`
                           commands the launch prints take it verbatim. The
                           flags, `AH_DETACH_AGENTS` and
                           `agents.detach = auto | always | never` are
                           [Auto-Daemonization.md](../Auto-Daemonization.md)
                           §"Choosing foreground or detached", resolved by the
                           one helper every launching command shares.
  --no-detach             Hold the foreground until the agent exits.
                           For a direct launcher this is already what `auto`
                           does: `auto` keeps the foreground and detaching is an
                           explicit request, because **Agent Harbor launches
                           agents by invoking these commands** inside a shell it
                           has marked `IN_AGENT_SHELL` (`ah review` gives every
                           reviewer's launcher that variable), so that signal
                           cannot also mean "the caller wants a detached
                           sub-session". The flag exists so a caller can force
                           the foreground over an `AH_DETACH_AGENTS` or
                           `agents.detach` that says otherwise.

  Sandbox (enabled by default):
  --no-sandbox            Disable sandbox (agent runs directly on host)
  --sandbox-type <TYPE>   Sandbox type: local, devcontainer, vm (default: local)
  --allow-network <BOOL>  Allow network access in sandbox (default: false)
  --allow-containers <BOOL> Allow container access in sandbox (default: true)
  --allow-vms <BOOL>     Allow VM workloads in sandbox (default: true)
  --allow-kvm <BOOL>      Allow KVM access in sandbox
                          (default: true on Linux hosts where /dev/kvm exists)

  Web & Research:
  --web                   Enable web search capabilities

  Desktop & Browser:
  --desktop [NAME]        Enable desktop automation session (auto-allocate or named)
  --browser [PROFILE]     Enable browser automation with named profile (default: "default")

  MCP Convenience Flags (inject well-known MCP servers):
  --puppeteer             Puppeteer browser automation
  --github                GitHub API
  --context7              Context7 library documentation
  --linear                Linear issue tracker
  --jira                  Jira / Atlassian issue tracker
  --slack                 Slack messaging
  --discord               Discord messaging
  --teams                 Microsoft Teams messaging

  Extensions (named bundles of skills + MCP servers + plugins + credentials + UI
  surfaces — see Extensions.md):
  --with <EXTENSION>[:KEY=VALUE]
                          Add a named session-affecting Extension for this launch
                          (repeatable), on top of the union of the tenant / team /
                          workspace / repo enabled Extensions (the merged
                          `extensions.*.enabled` keys). An optional
                          `:key=value` (repeatable per Extension) sets a per-task
                          option value, layered over the resolved scope options
                          for this one task and validated against the manifest's
                          `[[options]]` schema.
  --without <EXTENSION>   Remove a named Extension for this launch (repeatable);
                          removals always win. Also accepted by `ah agent start`.
  --role-with <ROLE>:<EXTENSION>[:KEY=VALUE]
                          Attach a session-affecting Extension to a specific role — a
                          session-loop sub-agent (`planning`, `implementation`,
                          `reviewer`, …) or a review role. The role's effective
                          set is `UNION(task session-affecting set, role set)`;
                          repeatable. Only `affects_sessions = true` Extensions are
                          eligible per-role. Review-role Extensions may instead be
                          declared as the `extensions` / `with` / `without` fields on
                          a `[[review_agents]]` entry in `.agents/config.toml`.
  --role-without <ROLE>:<EXTENSION>
                          Remove a named Extension from a role's set (repeatable);
                          removes from that role's union.

EXAMPLES
  # Start Claude interactively (sandbox enabled by default)
  ah claude

  # Start Codex with a prompt in non-interactive mode
  ah codex "Fix the failing test in auth.rs" --non-interactive

  # Start Claude in ACP mode with GitHub MCP server
  ah claude --acp --github

  # Disable sandbox for trusted local work
  ah codex --no-sandbox "Quick formatting fix"

  # Start Gemini with desktop automation and Puppeteer
  ah gemini --desktop --puppeteer "Automate the signup flow"

  # Allow network access in sandbox
  ah claude --allow-network true "Install dependencies and run tests"

  # Pass extra flags to the underlying Codex CLI
  ah codex "Refactor the parser" -- --full-auto

  # Launch Claude with the figma-wireframing Extension for this task only
  ah claude --with figma-wireframing "Wireframe the pricing page"

  # Set a per-task option value on an Extension for this launch
  ah claude --with repo-stats:window=90d "Summarize this quarter's throughput"

  # Give the reviewer role its own Extension for this launch
  ah claude --role-with reviewer:spec-review "Implement and review the change"
```

## 20a) Provisional Implemented Command Inventory

The following top-level command groups are implemented but remain provisional in this CLI spec until reviewed and accepted or replaced by a user-facing alternative:

- `ah open`: open Agent Harbor URLs in editor integrations.
- `ah editor`: editor integration helpers.
- `ah editor-mux`: editor integration multiplexer helpers.
- `ah messages`: channel message history for chat tools.
- `ah milestone`: milestone file management commands.
- `ah starting-points`: starting-point cache management commands.
- `ah voice`: voice pipeline debugging commands.
- `ah acp`: ACP access-point bridge/client plumbing, separate from the accepted `ah tui acp-client` entrypoint.

---

[← Back to CLI Overview](README.md)
