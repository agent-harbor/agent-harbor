# AH CLI — Command-Line and TUI Specification

<!-- cspell:words gcroots -->

## Overview

The AH CLI (`ah`) unifies local and remote workflows for launching and managing agent coding sessions. Running `ah` with no subcommands starts the user's preferred UI: the `ui` configuration key selects `tui` or `webui`, and the built-in default is `tui`. Subcommands provide scriptable operations for task/session lifecycle, configuration, repository management, and developer ergonomics.

The CLI honors the layered configuration model in [Configuration](../Configuration.md) (system, user, repo, repo-user, env, CLI flags). Flags map from config keys using the `--a-b-c` convention and env var prefix `AH_`.

### Implementation Approach

The AH CLI will be implemented in Rust using the Ratatui library for the TUI components. All core functionality will be developed as reusable Rust crate(s) with a clean separation of concerns:

- **Core crates**: Implement the business logic, configuration management, REST API client, local state management, and all operational functionality
- **CLI/TUI crate**: Provides a thin UI layer on top of the core crates using Ratatui for terminal interface components.

This architecture ensures maximum reusability - the core functionality can be used by different front-ends (TUI, WebUI, other CLIs) while maintaining consistent behavior and state management.

### CLI Parsing and User Experience

- The CLI parsing, help screens, and shell autocompletions are implemented using the **Clap** Rust crate and its companion crates:

- **clap**: Core command-line argument parser with derive macros for type-safe CLI definitions
- **clap_complete**: Generates shell completion scripts for bash, zsh, fish, and PowerShell
- **clap_mangen**: Generates man pages from CLI definitions
- **clap-verbosity-flag**: Standardized verbose/quiet flag handling

All CLI commands use Clap's derive API for type-safe argument parsing, ensuring compile-time validation of CLI structure and automatic generation of help text, usage examples, and shell completions. Help text includes examples and detailed descriptions.

See the clap guide: [How-to-use-clap](../../docs/research/How-to-use-clap.md).

### Documentation conventions (help text baseline)

To keep the CLI spec and generated help aligned, every command section in this document MUST include the following, mirroring guidance from the [Rust CLI book](https://rust-cli.github.io/book/in-depth/docs.html) and the [Better CLI help page](https://bettercli.org/design/cli-help-page/).

- **Synopsis block** using fenced code with the exact invocation string (`ah <command> [OPTIONS] [ARGS...]`).
- **DESCRIPTION** paragraph summarizing purpose and side-effects in one or two sentences.
- **OPTIONS** table or bullet list including flag name, parameter placeholder, default, and whether it is repeatable.
- **ARGUMENTS** section for positional parameters (if any).
- **Examples** (shell fenced code) for common workflows when the command warrants it.

When a command set is defined elsewhere (e.g., sandboxing or repo tooling), link to the section and still include at least the synopsis plus a pointer to detailed docs. The clap-derived help text in code MUST match the synopsis and option descriptions captured here so that generated man pages, `--help`, and the spec remain in sync.

Shell completions are provided via the `ah shell-completion` command group. They can be installed with `ah shell-completion install` or printed with `ah shell-completion script [shell]`.

## Primary Goals

- One tool for both the TUI dashboard and automation-ready commands
- First-class support for:
  - Local state mode (SQLite only)
  - Remote REST service mode (on-prem/private cloud), aligned with [REST-Service/API.md](../REST-Service/API.md)
  - Terminal multiplexers: tmux, zellij, screen
  - Devcontainers and local runtimes (including nosandbox, policy-gated)
  - IDE integrations (VS Code, Cursor, Windsurf) and terminal-based agents

## Modes of Operation

- **Local vs Remote:** Local mode manages state with a local SQLite DB and runs tasks on the current machine; see [Local-Mode](../Local-Mode.md). Remote mode targets an Agent Harbor REST service; the CLI becomes a thin client while execution/state live on the server; see [Remote-Mode](../Remote-Mode.md).
- **TUI vs WebUI:** `ah` can start either a terminal dashboard (TUI) or open the WebUI. The UIs present the same concepts (tasks, sessions, logs, time‑travel) with different affordances. See [TUI-PRD](../TUI-PRD.md) and [WebUI-PRD](../WebUI-PRD.md).
- **Orthogonal choices:** UI (TUI/WebUI) and execution location (local/remote) are orthogonal. Any combination is possible; e.g., run the TUI against a remote REST service or use the WebUI locally.
- **Fleets combine local and remote:** [Multi-OS testing fleets](../Multi-OS-Testing.md) can mix local and remote agents. For example, a local Linux container leader may have remote followers (e.g., a Windows VM on a server). The `ah` client and server may need to orchestrate together the connectivity between all the machines in the fleet.
- **Sandbox profiles (orthogonal):** When launching locally, sandbox profiles define the isolation level (local, container, VM, or nosandbox per policy). Local sandboxing is supported on Linux (using namespaces and seccomp) and macOS (using Seatbelt profiles and Endpoint Security). See [Sandbox-Profiles](../Sandbox-Profiles.md) and configuration mapping below.

## Global Behavior and Flags

- `ah` (no args): Launches the preferred UI. Config key `ui` controls whether this is `tui` or `webui`; built-in default is `tui`.
- Actual top-level global flags:
  - `--repo <PATH|URL>`: Target repository (filesystem path in local runs; git URL may be used by some servers). If omitted, AH auto-detects a VCS root by walking parent directories and checking all supported VCS.
  - `--config <PATH>`: Additional configuration file to load (sits just below CLI flags in precedence order).
  - `--api-base-url <URL>`: Base URL of the Agent Harbor REST server every REST-backed subcommand talks to, e.g. `ah --api-base-url https://harbor.corp session attach`. Declared `global = true` on the top-level parser, so it is accepted before or after any subcommand. ENV: `AH_API_BASE_URL`.
  - `--json`: Emit machine-readable JSON.
  - `--non-interactive`: Fail instead of prompting when user input is required.
  - `--quiet`: Reduce output
  - `--log-level <debug|info|warn|error>`: Defaults to `info` in release builds and `debug` in debug builds.
  - `--fs-snapshots <auto|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-winfsp|agentharborfs-interpose|agentharborfs-fskit|git|disable>`: Select snapshot strategy (default: `auto`). `auto` selects the provider that prepares an isolated working copy; naming a provider also turns on continuous snapshots (one after every file-changing tool call), which are otherwise off, and `disable` turns all snapshots off (see [FS-Snapshots-Overview § Continuous snapshots are opt-in](../FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in)). The `agentharborfs` value auto-selects the best AgentHarborFS transport for the platform — **FSKit on macOS 15.4+, WinFSP on Windows, FUSE on Linux**. `agentharborfs-fuse` forces FUSE (Linux and macOS-via-macFUSE); `agentharborfs-winfsp` forces the Windows File System Proxy backend (Windows only); `agentharborfs-interpose` forces library injection (macOS and Linux; also implemented on Windows via Detours DLL injection, but **not recommended there** — it has materially higher per-syscall cost than WinFSP and exists primarily as a measurement instrument and parity vehicle, see [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1); `agentharborfs-fskit` forces Apple FSKit (macOS 15.4+). On Windows, `agentharborfs-fuse` is accepted as a deprecated alias for `agentharborfs-winfsp` since the two share the AgentHarborFS overlay code path. With `--fs-snapshots auto` on Windows, AgentHarborFS/WinFSP is preferred over Git because the bench-nim measurements show it running at parity with vanilla wall-clock (vs. Git's worktree-copy cost).
  - `--experimental-features <gemini|copilot|cursor-cli|goose|managed-sandbox>`: Enable experimental features (can be specified multiple times). Currently supported: `gemini` (Google Gemini agent), `copilot` (GitHub Copilot CLI agent), `cursor-cli` (Cursor CLI agent), `goose` (Block's Goose agent), `managed-sandbox` (gates the provisional `ah agent inject-into-parent` and `ah managed-sandbox …` commands; see [Managed-Agent-Sandbox-Executor.md](../Managed-Agent-Sandbox-Executor.md)).
  - `--static-syscall-interception-method <supervisor|hybrid>`: Mechanism used to intercept tool-command `execve`s from a static (LD_PRELOAD-immune) agent under remote command routing. `supervisor` (default) is the persistent ptrace exec-supervisor (robust, linkage-agnostic); `hybrid` injects a shim + body-patches the agent's execve sites + arms a seccomp backstop, then detaches (near-zero steady-state overhead, x86_64-linux only; falls back to supervisor if arming fails). Precedence-participating (declared as `Option<T>` with no clap default; default applied after config merge). ENV: `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`; TOML: top-level `static-syscall-interception-method`. See [Configuration.md](../Configuration.md#static-syscall-interception).
  - `--ah-lib <PATH>`: Replace the built-in ah-lib runtime asset directory.
  - `--ah-lib-overlay <PATH>`: Overlay a directory on top of the active ah-lib. Overlay files take precedence.
  - `--self-digest`: Print the SHA-256 of the running `ah` binary to stdout and exit. Used internally by the recipe driver's cache-key composition (SC4, see [Project-VM-Recipes.md §"Cache key composition"](../Project-VM-Recipes.md#cache-key-composition) field 4). Prints the literal string `unknown` when the binary path cannot be resolved on this platform.
- Outbound Secret Shielding flags (accepted by the direct launchers `ah claude|codex|…`, `ah session new`, `ah code` and `ah acp client`) mask local project secrets in LLM traffic by reversibly tokenizing them in the proxy. Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider. A launch that would not carry them to the proxy is refused (see [Outbound-Secret-Shielding](../Outbound-Secret-Shielding.md) and the `[secret-shielding]` config in [Configuration](../Configuration.md)):
  - `--secret-shield <off|on>`: Set the shielding mode for this invocation, overriding config. `strict` is refused, and so is `on` together with `--no-monitoring`, because the proxy must be in path (see [Launches that are refused](../Outbound-Secret-Shielding.md#launches-that-are-refused)).
  - `--shield-secret <VALUE|@FILE>` (repeatable): Add a known secret value (or read it from `@FILE`) to shield for this invocation.
  - `--shield-from <PATH|GLOB>` (repeatable): Add secret-bearing files (e.g. `.env`, `*.pem`) whose values should be shielded.
  - `--shield-patterns <on|off>`: Toggle the detect-secrets-style backstop for undeclared secrets for this invocation.
- `--llm-api <ALIAS|URL>` (on the agent-launching commands) accepts more than a raw URL. A value containing `://` is used as-is; otherwise it is resolved as an alias:
  - **User `[[llm-provider]]` presets** by `name` (see [Configuration](../Configuration.md#llm-provider-presets)) — this is how you name your own endpoints, e.g. `local`, `1`, `2`, `m3`. A matched preset also supplies its default `model` and API key unless `--model` / `--llm-api-key` are given explicitly.
  - **Built-in aliases** for common backends: `ollama` (`http://localhost:11434/v1`), `llamacpp` (`http://localhost:8080/v1`), and the well-known cloud providers `openai`, `anthropic`, `openrouter`, `google`, `cursor`, `github`. User presets take precedence over built-ins with the same name.
  - An unknown alias is a hard error listing the known ones. So `--llm-api local`, `--llm-api ollama`, or `--llm-api 1` all work once the corresponding preset (or built-in) exists. Resolution is applied by the direct agent launchers (`ah <agent>` / `ah code`) and the ACP client.
- Shared REST client flags are accepted by REST-backed command groups, not by every subcommand: `--remote-server <NAME|URL>`, `--api-key <KEY>`, `--bearer-token <TOKEN>`, and `--team <TEAM>` (the active team id, sent as `X-AH-Team`; falls back to `$AH_TEAM`).
- Command-local flags include `--workspace`, `--multiplexer`, `--working-copy`, and `--overlay-materialization`; they are documented on the command groups that accept them.

## Subcommands

## Subcommand Index

The subcommands of `ah` are detailed in dedicated specification documents:

| Command Group                                                                   | Specification                                  | Summary                                                                                                                              |
| ------------------------------------------------------------------------------- | ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `ah server`                                                                     | [server.md](./server.md)                       | Long-lived server, package activation hooks, enrollment agent, worker daemons, and fleet orchestration                               |
| `ah` / `ah tui`                                                                 | [tui.md](./tui.md)                             | Terminal user interface, Arena mode, and multiplexer integration                                                                     |
| `ah task`                                                                       | [task.md](./task.md)                           | Task creation, execution locations, scheduled tasks, and remote runs                                                                 |
| `ah session`                                                                    | [session.md](./session.md)                     | Session lifecycle, interactive driving, sharing, viewing, diffs, and timeline                                                        |
| `ah snapshot` / `ah branch`                                                     | [snapshot.md](./snapshot.md)                   | Filesystem snapshots, branching, feedback, and REST parity matrix                                                                    |
| `ah manager`                                                                    | [manager.md](./manager.md)                     | Manager agent channels and chat network onboarding                                                                                   |
| `ah inbox`                                                                      | [inbox.md](./inbox.md)                         | ☐ The inbox as a list, a stream, and a next/prev cursor in priority order                                                            |
| `ah capabilities`                                                               | [capabilities.md](./capabilities.md)           | The capability registry, the capability policy and who settled each approval request; read only                                      |
| `ah approvals`                                                                  | [approvals.md](./approvals.md)                 | To be removed (decided 2026-12-15); local apps decide as approved apps                                                               |
| `ah proposals`                                                                  | [proposals.md](./proposals.md)                 | Write-gated connector tool calls held for approval: list, show, approve (run once), reject; the connector gateway                    |
| `ah repo` / `ah project`                                                        | [repo.md](./repo.md)                           | Repository discovery, instructions, and health checks                                                                                |
| `ah runtime`                                                                    | [runtime.md](./runtime.md)                     | Runtime agent and host capability inspection                                                                                         |
| `ah config`                                                                     | [config.md](./config.md)                       | Layered configuration inspection and editing                                                                                         |
| `ah agent-config` / `ah agent-hook run` / `ah <agent> --show-agent-config`      | [agent-config.md](./agent-config.md)           | ☐ What the shared `[agent-config]` section delivers to an agent: the launch report, without launching (and the hook shim agents run) |
| `ah service` / `ah webui`                                                       | [webui.md](./webui.md)                         | Local service and WebUI launcher convenience commands                                                                                |
| `ah shell-completion`                                                           | [completion.md](./completion.md)               | Shell autocompletion script generation and installation                                                                              |
| `ah bundle` / `ah ask` / `ah research` / `ah spec` / `ah plan` / `ah implement` | [ai-workflow.md](./ai-workflow.md)             | AI research campaigns, bundle creation, and spec/plan workflows                                                                      |
| `ah chat` / `ah cloud-agent`                                                    | [chat.md](./chat.md)                           | Cloud LLM chat and ephemeral agent sessions                                                                                          |
| `ah vm`                                                                         | [vm.md](./vm.md)                               | VM management, lifecycle, recipes, and virtualization drivers                                                                        |
| `ah cloud aws`                                                                  | [cloud-aws.md](./cloud-aws.md)                 | AWS account contract tools: the doctor and launch gate, audit and reap of `ah:managed` resources                                     |
| `ah executor`                                                                   | [executor.md](./executor.md)                   | Executor discovery and capabilities, remote executor management, status, and draining                                                |
| `ah fleet`                                                                      | [fleet.md](./fleet.md)                         | ☐ Balance of inference, compute and backlog; remedies, issue hunting and fleet economics                                             |
| `ah gc`                                                                         | [gc.md](./gc.md)                               | Garbage collection of workspaces, sessions, and snapshots                                                                            |
| `ah telemetry`                                                                  | [telemetry.md](./telemetry.md)                 | OpenTelemetry exporter status and end-to-end self-test                                                                               |
| `ah search`                                                                     | [search.md](./search.md)                       | Semantic indexing, local agent session search, and federated search                                                                  |
| `ah lint`                                                                       | [lint.md](./lint.md)                           | Specification and milestone linting gates                                                                                            |
| `ah milestone`                                                                  | [milestone.md](./milestone.md)                 | Milestone tracking, status queries, and verification gates                                                                           |
| `ah voice`                                                                      | [voice.md](./voice.md)                         | Voice interface and transcription channels                                                                                           |
| `ah workspace`                                                                  | [workspace.md](./workspace.md)                 | Workspace allocation, isolation modes, and path management                                                                           |
| `ah execution-profile`                                                          | [execution-profile.md](./execution-profile.md) | Shared execution profiles: pure preview, publication and revisions                                                                   |
| `ah agent ui`                                                                   | [agent-ui.md](./agent-ui.md)                   | In-session user presence introspection and remote UI attention steering                                                              |
| `ah agent command` / `ah agent issue`                                           | [server.md](./server.md)                       | In-session agent-invoked commands: fork, messaging, and confirmed-defect reporting                                                   |
| `ah agent conversation` / `ah agent areq`                                       | [manager.md](./manager.md)                     | The Manager's tools: start and settle conversations, propose and track requirements                                                  |
| `ah <agent>` (direct launchers)                                                 | [direct-launchers.md](./direct-launchers.md)   | Direct launchers for Claude, Codex, Gemini, Copilot, Cursor, Goose                                                                   |
| `ah code`                                                                       | [code.md](./code.md)                           | Direct coding agent launcher                                                                                                         |
| `ah review`                                                                     | [review.md](./review.md)                       | Automated code review workflows                                                                                                      |
| `ah system`                                                                     | [system.md](./system.md)                       | System-level configuration and hardware inspection                                                                                   |
| `ah extensions`                                                                 | [extensions.md](./extensions.md)               | Extensions bundle package management (skills, MCP servers, plugins, options)                                                         |
| `ah credentials`                                                                | [credentials.md](./credentials.md)             | Credential acquisition, encryption, vault storage, and platform sync                                                                 |
| `ah account-limits`                                                             | [account-limits.md](./account-limits.md)       | Every account's usage limits as a verb of its own; ☐ fleet-wide from the hub, with a marked local fallback                           |
| `ah browser` / `ah browser-profiles`                                            | [browser.md](./browser.md)                     | Headless/headed browser automation and profile cookie management                                                                     |
| `ah chat-history`                                                               | [chat-history.md](./chat-history.md)           | Encrypted chat history backfill, search, and export/import between devices of one vault                                              |
| `ah history` / `ah mcp history`                                                 | [history.md](./history.md)                     | Search and read the granted history sources through the daemon; the history MCP server for agents                                    |
| `ah login` / `ah logout`                                                        | [login.md](./login.md)                         | Platform authentication, fleet enrollment, and session teardown                                                                      |
| `ah desktop`                                                                    | [desktop.md](./desktop.md)                     | Desktop automation, accessibility tree inspection, input injection, and login sessions                                               |
| `ah onboard`                                                                    | [onboard.md](./onboard.md)                     | Interactive first-time setup and toolchain onboarding wizard                                                                         |
| `ah open`                                                                       | [open.md](./open.md)                           | URL scheme dispatch and editor focus integration                                                                                     |
| `ah ssh` / `ah winrm`                                                           | [ssh.md](./ssh.md)                             | Remote session launchers over SSH and WinRM                                                                                          |
| `ah team` / `ah grants`                                                         | [team.md](./team.md)                           | Organization teams, membership, and BYOS authorization grants                                                                        |
| `ah profile badge`                                                              | [profile.md](./profile.md)                     | Public telemetry badge settings, README embed snippet and static export                                                              |
| `ah sandbox`                                                                    | [sandbox.md](./sandbox.md)                     | Command execution inside isolated Linux/macOS/Windows sandboxes, in-process or as a daemon sandbox job                               |
| `ah db`                                                                         | [db.md](./db.md)                               | Explicit repair of an unrecognized local database and import of other databases                                                      |

## Local State

Local enumeration and management of running sessions is backed by the canonical state database described in [State-Persistence.md](../State-Persistence.md). The SQLite database is authoritative for task and session records.

## Server Lifecycle and Auto-Spawning

`ah webui`, `ah server`, and CLI auto-spawning all invoke the shared server lifecycle in the codebase, with liveness recorded in `server.pid`.

## Multiplexer Integration

Selection:

- `--multiplexer` config value determines which tool is used. Autodetect if unset (tmux > zellij > screen if found in PATH).

Layout on launch:

- Open one pane per session running the Agent Harbor session TUI, in a new window of the current session (or a new session if none), or split beside the dashboard per the launch split mode ([TUI-PRD.md → Task Window and Workspace Tools](../TUI-PRD.md#task-window-and-workspace-tools)).
  - A terminal, a VCS changes viewer and an editor in the task's workspace are opened from the session TUI (leader `t`/`g`/`e`), configured under `[workspace-tools]`. `tui-user-shell`, which named the former left pane's command, is a deprecated alias of `workspace-tools.terminal`.
  - Recording scope is configurable via `session-recording-scope` with values `agent-tool` (default) or `tui-window`.

Remote attach:

- Using SSH details from the REST service, run the appropriate attach command remotely (e.g., `ssh -t host tmux new-session -A -s ah:<id> ...`).

Devcontainers:

- When `runtime` is `devcontainer`, the session runs inside the container, and so do the workspace tools opened from its session TUI; the multiplexer window that shows them stays on the host.

## Runtime and Workspace Behavior

- Snapshot selection (auto): ZFS → Btrfs → AgentHarborFS → Git. See [FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md).
- In-place runs: `--working-copy in-place` (or `working-copy = "in-place"`) executes directly on the user’s working copy. Continuous snapshots are off unless `--fs-snapshots` (or the `fs-snapshots` key) names a provider; then they are taken when the provider supports in‑place capture (e.g., Git shadow commits; ZFS/Btrfs only of a dataset the session owns). If `--fs-snapshots disable` is set, snapshots are off regardless of working-copy mode.

Commit step details:

- If `create-metadata-commits == yes`: create a metadata-only commit on the selected branch carrying the standardized metadata lines; this preserves auditability while keeping the workspace clean.
- If both are disabled for commits: skip the commit step entirely.
- Disabled sandbox local runs require explicit `--sandbox disabled` and may be disabled by admin policy.

## Session Workspace Recording

Before spawning the agent process (local mode), AH writes to the local state DB:

- provider (zfs|btrfs|agentharborfs|git|disable)
- working-copy (auto|cow-overlay|worktree|in-place) — resolved value
- workspace_path (if prepared): where the agent's processes run. For a working copy bound over the source path (a ZFS or Btrfs clone, and on Linux an AgentHarborFS branch made through the kernel transport) that is the source path, and the working copy's own path is recorded beside it as the bound clone
- continuous snapshots (`continuousSnapshots`: `on|off`): the launch's opt-in decision, the one it exports to the agent as `AH_CONTINUOUS_SNAPSHOTS` ([FS-Snapshots-Overview.md § Continuous snapshots are opt-in](../FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in)). A launcher writes it only when the record holds none, so it never overwrites the decision the REST server recorded for a session it created. The REST server's automatic per-event snapshots read this key, not the provider (the provider says which provider made the workspace, not whether the session is snapshotted), and take them only for a session the server created itself (FS-Snapshots-Overview.md, same section).
- provider metadata (JSON): e.g., for Git, `shadowRepoPath` and `worktreesDir`; for AgentHarborFS, branch id and `transport`, the transport the branch was made through (`fuse`, FUSE-T included; `fskit`; `winfsp`; `interpose`; the provider stays `agentharborfs`, as `agentharborfs-<transport>` is only an `--fs-snapshots` selector value), which consumers that label the session's snapshots or report what they capture read. Every AgentHarborFS workspace records one. `ah branch create` does not report the transport it chose, so the launcher reads it from the shape of the branch's cleanup token (an interpose token, a kernel-transport token naming `fuse` — `winfsp` on Windows — or, on macOS, an FSKit session's opaque id), then from its own `--fs-snapshots` selector, then from the platform's default transport; on macOS every opaque token therefore reads as `fskit`, including a branch made from a snapshot of an interpose session; for ZFS/Btrfs, dataset/subvolume identifiers

Subsequent FsSnapshots are appended to `fs_snapshots` with provider/ref/path/metadata.

Remote mode: the REST service records equivalent fields in its backend store; the client does not write local DB entries for remote sessions.

- Delivery modes: PR, Branch push, Patch artifact (as in REST spec).

## IDE and Terminal Agent Integration

- Launch IDEs using the `ah session run <SESSION_ID> <PROCESS> [ARGS...]` command, which executes the IDE within the session namespace. Example: `ah session run <SESSION_ID> vscode` or `ah session run <SESSION_ID> cursor`.
- A terminal-based editor beside the agent is opened from the session TUI (leader `e`, `workspace-tools.editor`), in a new window or pane per `workspace-tools.placement`.

## Examples

Create a task locally and immediately open TUI window/panes:

```bash
ah task \
  --prompt "Refactor checkout service for reliability" \
  --repo . \
  --agent openhands \
  --runtime devcontainer \
  --branch main \
  --instances 2
```

Specify Codex with automation enabled and a specific browser profile:

```bash
ah task \
  --prompt "Kick off Codex" \
  --agent codex \
  --browser-profile work-codex \
  --browser-automation true
```

Run without web automation (browser profile is ignored when automation is disabled):

```bash
ah task \
  --prompt "Run without web automation" \
  --agent openhands \
  --browser-automation false
```

List and tail logs for sessions:

```bash
ah session list --status running --json
ah session logs my-repo/feature/auth-refactor -f --tail 500
```

Attach to a running session window:

```bash
ah attach my-repo/feature/auth-refactor --pane left
```

Inspect sandbox audit trail for a session:

```bash
ah session audit <SESSION_ID> [--format <text|json>] [--tail <N>] [--follow]

DESCRIPTION: Print the sandbox audit log for a session. The log includes filesystem approval prompts, network access decisions, and resource usage deltas captured by the sandbox supervisor. For remote sessions the CLI streams the same audit events exposed by the REST service so results match the WebUI/TUI.

OPTIONS:
  --format <text|json>   Output format (default: text)
  --tail <N>             Return only the most recent N entries
  --follow               Stream live audit events until interrupted

See [Sandboxing/Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md) for policy configuration and event schema details.
```

Run the TUI against a REST service:

```bash
ah tui --remote-server office-1 --multiplexer tmux
```

Start local REST service and WebUI for a single developer:

```bash
ah webui --local --port 8080 --rest http://127.0.0.1:8081
```

## General Exit Codes

- 0 success; non-zero on validation, environment, or network errors (with descriptive stderr messages).

For detailed exit codes specific to the `ah task` command, see the [Exit Codes](task.md#exit-codes) section.

## Security Notes

- Honors admin-enforced config. Secrets never printed. `nosandbox` runtime gated and requires explicit opt-in.
- For sandbox command invocation details, see [sandbox.md](./sandbox.md).
