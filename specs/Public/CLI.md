## AH CLI — Command-Line and TUI Specification

<!-- cspell:words gcroots -->

### Overview

The AH CLI (`ah`) unifies local and remote workflows for launching and managing agent coding sessions. Running `ah` with no subcommands starts the user's preferred UI: the `ui` configuration key selects `tui` or `webui`, and the built-in default is `tui`. Subcommands provide scriptable operations for task/session lifecycle, configuration, repository management, and developer ergonomics.

The CLI honors the layered configuration model in [Configuration](Configuration.md) (system, user, repo, repo-user, env, CLI flags). Flags map from config keys using the `--a-b-c` convention and env var prefix `AH_`.

#### Implementation Approach

The AH CLI will be implemented in Rust using the Ratatui library for the TUI components. All core functionality will be developed as reusable Rust crate(s) with a clean separation of concerns:

- **Core crates**: Implement the business logic, configuration management, REST API client, local state management, and all operational functionality
- **CLI/TUI crate**: Provides a thin UI layer on top of the core crates using Ratatui for terminal interface components.

This architecture ensures maximum reusability - the core functionality can be used by different front-ends (TUI, WebUI, other CLIs) while maintaining consistent behavior and state management.

#### CLI Parsing and User Experience

- The CLI parsing, help screens, and shell autocompletions are implemented using the **Clap** Rust crate and its companion crates:

- **clap**: Core command-line argument parser with derive macros for type-safe CLI definitions
- **clap_complete**: Generates shell completion scripts for bash, zsh, fish, and PowerShell
- **clap_mangen**: Generates man pages from CLI definitions
- **clap-verbosity-flag**: Standardized verbose/quiet flag handling

All CLI commands use Clap's derive API for type-safe argument parsing, ensuring compile-time validation of CLI structure and automatic generation of help text, usage examples, and shell completions. Help text includes examples and detailed descriptions.

See the clap guide: [How-to-use-clap](../Research/How-to-use-clap.md).

#### Documentation conventions (help text baseline)

To keep the CLI spec and generated help aligned, every command section in this document MUST include the following, mirroring guidance from the [Rust CLI book](https://rust-cli.github.io/book/in-depth/docs.html) and the [Better CLI help page](https://bettercli.org/design/cli-help-page/).

- **Synopsis block** using fenced code with the exact invocation string (`ah <command> [OPTIONS] [ARGS...]`).
- **DESCRIPTION** paragraph summarizing purpose and side-effects in one or two sentences.
- **OPTIONS** table or bullet list including flag name, parameter placeholder, default, and whether it is repeatable.
- **ARGUMENTS** section for positional parameters (if any).
- **Examples** (shell fenced code) for common workflows when the command warrants it.

When a command set is defined elsewhere (e.g., sandboxing or repo tooling), link to the section and still include at least the synopsis plus a pointer to detailed docs. The clap-derived help text in code MUST match the synopsis and option descriptions captured here so that generated man pages, `--help`, and the spec remain in sync.

Shell completions are provided via the `ah shell-completion` command group. They can be installed with `ah shell-completion install` or printed with `ah shell-completion script [shell]`.

### Primary Goals

- One tool for both the TUI dashboard and automation-ready commands
- First-class support for:
  - Local state mode (SQLite only)
  - Remote REST service mode (on-prem/private cloud), aligned with [REST-Service/API.md](REST-Service/API.md)
  - Terminal multiplexers: tmux, zellij, screen
  - Devcontainers and local runtimes (including nosandbox, policy-gated)
  - IDE integrations (VS Code, Cursor, Windsurf) and terminal-based agents

### Modes of Operation

- **Local vs Remote:** Local mode manages state with a local SQLite DB and runs tasks on the current machine; see [Local-Mode](Local-Mode.md). Remote mode targets an Agent Harbor REST service; the CLI becomes a thin client while execution/state live on the server; see [Remote-Mode](Remote-Mode.md).
- **TUI vs WebUI:** `ah` can start either a terminal dashboard (TUI) or open the WebUI. The UIs present the same concepts (tasks, sessions, logs, time‑travel) with different affordances. See [TUI-PRD](TUI-PRD.md) and [WebUI-PRD](WebUI-PRD.md).
- **Orthogonal choices:** UI (TUI/WebUI) and execution location (local/remote) are orthogonal. Any combination is possible; e.g., run the TUI against a remote REST service or use the WebUI locally.
- **Fleets combine local and remote:** [Multi-OS testing fleets](Multi-OS-Testing.md) can mix local and remote agents. For example, a local Linux container leader may have remote followers (e.g., a Windows VM on a server). The `ah` client and server may need to orchestrate together the connectivity between all the machines in the fleet.
- **Sandbox profiles (orthogonal):** When launching locally, sandbox profiles define the isolation level (local, container, VM, or nosandbox per policy). Local sandboxing is supported on Linux (using namespaces and seccomp) and macOS (using Seatbelt profiles and Endpoint Security). See [Sandbox-Profiles](Sandbox-Profiles.md) and configuration mapping below.

### Global Behavior and Flags

- `ah` (no args): Launches the preferred UI. Config key `ui` controls whether this is `tui` or `webui`; built-in default is `tui`.
- Actual top-level global flags:
  - `--repo <PATH|URL>`: Target repository (filesystem path in local runs; git URL may be used by some servers). If omitted, AH auto-detects a VCS root by walking parent directories and checking all supported VCS.
  - `--config <PATH>`: Additional configuration file to load (sits just below CLI flags in precedence order).
  - `--json`: Emit machine-readable JSON.
  - `--non-interactive`: Fail instead of prompting when user input is required.
  - `--quiet`: Reduce output
  - `--log-level <debug|info|warn|error>`: Defaults to `info` in release builds and `debug` in debug builds.
  - `--fs-snapshots <auto|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-winfsp|agentharborfs-interpose|agentharborfs-fskit|git|disable>`: Select snapshot strategy (default: `auto`). The `agentharborfs` value auto-selects the best AgentHarborFS transport for the platform — **FSKit on macOS 15.4+, WinFSP on Windows, FUSE on Linux**. `agentharborfs-fuse` forces FUSE (Linux and macOS-via-macFUSE); `agentharborfs-winfsp` forces the Windows File System Proxy backend (Windows only); `agentharborfs-interpose` forces library injection (macOS and Linux; also implemented on Windows via Detours DLL injection, but **not recommended there** — it has materially higher per-syscall cost than WinFSP and exists primarily as a measurement instrument and parity vehicle, see [Local-Sandboxing-on-Windows.md](Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1); `agentharborfs-fskit` forces Apple FSKit (macOS 15.4+). On Windows, `agentharborfs-fuse` is accepted as a deprecated alias for `agentharborfs-winfsp` since the two share the AgentHarborFS overlay code path. With `--fs-snapshots auto` on Windows, AgentHarborFS/WinFSP is preferred over Git because the bench-nim measurements show it running at parity with vanilla wall-clock (vs. Git's worktree-copy cost).
  - `--experimental-features <gemini|copilot|cursor-cli|goose|managed-sandbox>`: Enable experimental features (can be specified multiple times). Currently supported: `gemini` (Google Gemini agent), `copilot` (GitHub Copilot CLI agent), `cursor-cli` (Cursor CLI agent), `goose` (Block's Goose agent), `managed-sandbox` (gates the provisional `ah agent inject-into-parent` and `ah managed-sandbox …` commands; see [Managed-Agent-Sandbox-Executor.md](Managed-Agent-Sandbox-Executor.md)).
  - `--static-syscall-interception-method <supervisor|hybrid>`: Mechanism used to intercept tool-command `execve`s from a static (LD_PRELOAD-immune) agent under remote command routing. `supervisor` (default) is the persistent ptrace exec-supervisor (robust, linkage-agnostic); `hybrid` injects a shim + body-patches the agent's execve sites + arms a seccomp backstop, then detaches (near-zero steady-state overhead, x86_64-linux only; falls back to supervisor if arming fails). Precedence-participating (declared as `Option<T>` with no clap default; default applied after config merge). ENV: `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`; TOML: top-level `static-syscall-interception-method`. See [Configuration.md](Configuration.md#static-syscall-interception).
  - `--ah-lib <PATH>`: Replace the built-in ah-lib runtime asset directory.
  - `--ah-lib-overlay <PATH>`: Overlay a directory on top of the active ah-lib. Overlay files take precedence.
  - `--self-digest`: Print the SHA-256 of the running `ah` binary to stdout and exit. Used internally by the recipe driver's cache-key composition (SC4, see [Project-VM-Recipes.md §"Cache key composition"](Project-VM-Recipes.md#cache-key-composition) field 4). Prints the literal string `unknown` when the binary path cannot be resolved on this platform.
- Outbound Secret Shielding flags (accepted by agent-launching commands — the direct launchers `ah claude|codex|…`, `ah agent start`, `ah agent record`, and `ah review`) keep local project secrets out of LLM traffic by reversibly tokenizing them in the proxy (see [Outbound-Secret-Shielding](Outbound-Secret-Shielding.md) and the `[secret-shielding]` config in [Configuration](Configuration.md)):
  - `--secret-shield <off|on|strict>`: Set the shielding mode for this invocation, overriding config. `strict` fails closed on outbound bodies it cannot fully scan; `strict` together with `--no-monitoring` is rejected because the proxy must be in path.
  - `--shield-secret <VALUE|@FILE>` (repeatable): Add a known secret value (or read it from `@FILE`) to shield for this invocation.
  - `--shield-from <PATH|GLOB>` (repeatable): Add secret-bearing files (e.g. `.env`, `*.pem`) whose values should be shielded.
  - `--shield-patterns <on|off>`: Toggle the detect-secrets-style backstop for undeclared secrets for this invocation.
- `--llm-api <ALIAS|URL>` (on the agent-launching commands) accepts more than a raw URL. A value containing `://` is used as-is; otherwise it is resolved as an alias:
  - **User `[[llm-provider]]` presets** by `name` (see [Configuration](Configuration.md#llm-provider-presets)) — this is how you name your own endpoints, e.g. `local`, `1`, `2`, `m3`. A matched preset also supplies its default `model` and API key unless `--model` / `--llm-api-key` are given explicitly.
  - **Built-in aliases** for common backends: `ollama` (`http://localhost:11434/v1`), `llamacpp` (`http://localhost:8080/v1`), and the well-known cloud providers `openai`, `anthropic`, `openrouter`, `google`, `cursor`, `github`. User presets take precedence over built-ins with the same name.
  - An unknown alias is a hard error listing the known ones. So `--llm-api local`, `--llm-api ollama`, or `--llm-api 1` all work once the corresponding preset (or built-in) exists. Resolution is applied by the direct agent launchers (`ah <agent>` / `ah code`) and the ACP client.
- Shared REST client flags are accepted by REST-backed command groups, not by every subcommand: `--remote-server <NAME|URL>`, `--api-key <KEY>`, and `--bearer-token <TOKEN>`.
- Command-local flags include `--workspace`, `--multiplexer`, `--working-copy`, and `--overlay-materialization`; they are documented on the command groups that accept them.

### Subcommands

### 0) Daemon Activation and Package Hooks

Package managers and installers use a daemon activation command to publish a
newly installed Agent Harbor version for future invocations and, when a daemon
is already running, to request the hot-upgrade handoff. This command is a
package-manager-neutral boundary: it understands installed Agent Harbor version
directories, activation-store metadata, daemon PID/socket discovery, and daemon
handoff. It does **not** understand how a package manager stages, pins, or
garbage-collects those installed files.

#### ah daemon activate-installed-version

```text
ah daemon activate-installed-version [OPTIONS]
```

DESCRIPTION

Activate a complete installed Agent Harbor version and make it current for new
daemon/session processes. If the current daemon PID file names a live old
daemon, the command starts the new version's daemon binary with the hot-upgrade
handoff flags and passes through the advertised sockets from the PID file. The
current pointer is published after the successor daemon has taken over the PID
file; if the successor fails before takeover, activation fails and the previous
current pointer remains in place. If no daemon is running, activation succeeds
after publishing the current version.

This command is intended for package activation hooks, Home Manager activation
scripts, Homebrew post-install/upgrade hooks, app first-launch activation, and
Windows installer/app activation helpers. It is safe to run repeatedly for the
same installed version.

OPTIONS

- `--installed-version-dir <PATH>`: Complete Agent Harbor version directory to
  activate. The directory must contain the daemon binary and every file needed
  by future daemon/session processes.
- `--activation-store <PATH>`: Mutable Agent Harbor activation store. Defaults
  from `AH_ACTIVATION_STORE` when set.
- `--storage-mode <managed|external-immutable>`: How lifecycle is owned.
  `managed` means the directory is under the activation store and Agent Harbor
  cleanup may remove it after live references drain. `external-immutable` means
  a package manager owns the directory and Agent Harbor only records references.
- `--version-id <ID>`: Stable installed-version identifier. Required for
  `managed`; optional for `external-immutable` when the directory basename is
  sufficient for diagnostics.
- `--runtime-channel <NAME>`: Package channel or installer family such as
  `nix`, `native-linux`, `portable-linux`, `appimage`, `homebrew`, `macos-app`, or
  `windows-msi`. Defaults to `package`.
- `--daemon-bin <PATH>`: Daemon-capable `ah` binary to probe and start. Defaults
  to `<installed-version-dir>/bin/ah`.
- `--runtime-pin <PATH>`: Optional package-manager-owned pin that keeps an
  external immutable version alive while this daemon generation is running. Nix
  passes an indirect GC root here; other package managers may omit it.
- `--pid-file <PATH>`: Hidden package/test override for daemon PID discovery.
- `--control-sock <PATH>`: Hidden package/test override when the PID file cannot
  provide a control socket.

ARGUMENTS

None.

Examples

```bash
# Nix/Home Manager: package manager owns the immutable store path and GC root.
ah daemon activate-installed-version \
  --installed-version-dir /nix/store/hash-agent-harbor \
  --storage-mode external-immutable \
  --runtime-channel nix \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store" \
  --runtime-pin "$XDG_STATE_HOME/agent-harbor/nix-gcroots/daemon-hash"

# Native Linux: package hook has already copied the payload into the activation store.
ah daemon activate-installed-version \
  --installed-version-dir /var/lib/agent-harbor/versions/1.2.3 \
  --storage-mode managed \
  --version-id 1.2.3 \
  --runtime-channel native-linux \
  --activation-store /var/lib/agent-harbor

# Portable Linux tarball: user extracted an immutable side-by-side payload.
ah daemon activate-installed-version \
  --installed-version-dir "$HOME/opt/agent-harbor/agent-harbor-portable-1.2.3-x86_64-linux" \
  --storage-mode external-immutable \
  --runtime-channel portable-linux \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"

# Linux AppImage: user created an immutable side-by-side AppImage root.
ah daemon activate-installed-version \
  --installed-version-dir "$HOME/.local/share/agent-harbor/versions/agent-harbor-appimage-1.2.3-x86_64-linux" \
  --storage-mode external-immutable \
  --runtime-channel appimage \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"
```

Package integrations must not call this command before their installed-version
directory is complete and validated. The command may probe executable bits and
`ah --version`, but installer-specific checks such as package signatures,
code-signing identities, Nix GC roots, Homebrew cleanup policy, LaunchDaemon
installation, or MSI file-lock behavior remain the installer's responsibility.

#### ah daemon cleanup-installed-version

```text
ah daemon cleanup-installed-version [OPTIONS]
```

DESCRIPTION

Clean up or probe an installed Agent Harbor version through the activation
store. The command refuses the current managed version and refuses any root with
live daemon, runner, mount, mapped-shim, voice, or external references. When
cleanup is blocked, it prints the blocking reference id, kind, PID when known,
referenced root, and GC root when present.

For `managed` storage, Agent Harbor owns the directory under the activation
store and may remove it after it is no longer current and no live references
point at it. For `external-immutable` storage, the package manager owns the
directory; the command checks live blockers and then reports that the root is
not managed without deleting package-owned files.

OPTIONS

- `--activation-store <PATH>`: Mutable Agent Harbor activation store. Defaults
  from `AH_ACTIVATION_STORE` when set.
- `--storage-mode <managed|external-immutable>`: Lifecycle ownership for the
  cleanup request.
- `--version-id <ID>`: Managed installed-version identifier to remove. Required
  for `managed`.
- `--installed-version-dir <PATH>`: External immutable installed-version
  directory to probe. Required for `external-immutable`.

Examples

```bash
# Remove an old managed native Linux activation-store version after references drain.
ah daemon cleanup-installed-version \
  --storage-mode managed \
  --version-id 1.2.2 \
  --activation-store /var/lib/agent-harbor

# Probe a Nix store path before allowing package-manager garbage collection.
ah daemon cleanup-installed-version \
  --storage-mode external-immutable \
  --installed-version-dir /nix/store/hash-agent-harbor \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"

# Probe an old portable tarball extraction before user-owned cleanup.
ah daemon cleanup-installed-version \
  --storage-mode external-immutable \
  --installed-version-dir "$HOME/opt/agent-harbor/agent-harbor-portable-1.2.2-x86_64-linux" \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"
```

### 1) TUI

- `ah` — Launches the preferred UI selected by config key `ui` (`tui` by default, `webui` when configured).
- `ah tui [--multiplexer <auto|tmux|zellij|screen|ah>] [--name <NAME>] [--remote-server <NAME|URL>]` — Auto-attaches to or launches the configured multiplexer session, then starts the TUI dashboard within it. See [TUI-PRD](TUI-PRD.md) for full UI details and flows.
- `ah tui dashboard [--remote-server <NAME|URL>] [--api-key <KEY>] [--bearer-token <TOKEN>] [--name <NAME>]` — Launches the TUI dashboard directly (for use within multiplexer windows). `dashboard` does not accept `--multiplexer`; multiplexer management belongs to the parent `ah tui` entrypoint.
- `ah tui acp-client --acp-agent-cmd <CMD> [--model <MODEL>] [--prompt <TEXT>] [--non-interactive] [--output-format <text|json|stream-json|basic-text>] [--session-home <PATH>] [--task-manager-socket <PATH>]` — Accepted ACP client entrypoint for driving external ACP-compatible agents from the TUI stack.
- The main `ah tui` command handles multiplexer session management; the `dashboard` subcommand provides the actual task management interface.
- With `--remote-server` (or configured `remote-server`), the same dashboard is presented, but task windows may attach to remote sessions over SSH. See [Multi‑OS Testing](Multi-OS-Testing.md) for details on QUIC control plane, SSH via HTTP CONNECT, and client‑side relay in hybrid fleets.

The default value of the `tui.multiplexer` configuration value is `auto` which attempts to detect whether the `ah tui` command was launched in an already supported terminal or a multiplexer. If a supported terminal is detected, the `ah tui` invocation is replaced with an `ah tui dashboard` process (i.e. using exec).

When multiplexer is set to a specific value, `ah tui` attaches to an existing AH session of the specified multiplexer or launches a new one. When the default session already exists and no `--name` is given, a new isolated instance is auto-generated (named "2", "3", etc.) so multiple dashboards can run side-by-side.

#### `--name <NAME>` (Multi-Dashboard Isolation)

The `--name` flag creates a fully isolated dashboard instance. Each named instance derives:

- A **separate tmux socket** (`agent-harbor-<NAME>`) so session state is independent.
- A **separate session name** and **log file** to avoid collisions between concurrent dashboards.
- The instance name is exported as `AH_INSTANCE_NAME` for subsystems that need it.

For example, `ah tui --name dev` starts a "dev" dashboard that runs alongside the default one without interference.

**Validation**: names must be ASCII alphanumeric, hyphens, or underscores, and at most 32 characters.

**Auto-naming**: when no `--name` is given and a default dashboard session already exists, the next available numeric name ("2", "3", ..., "99") is chosen automatically, falling back to `pid-<PID>` if all slots are occupied.

#### Multiplexer window references

A session's window and pane references are recorded when the session is created
and used for its whole lifetime — to attach to it, to send it input, and to tear
it down.

**Invariant: a reference resolves to the same pane for as long as the session
exists.** Creating a later session must never change which pane an earlier
session's reference addresses.

This is a correctness requirement rather than a convenience. A reference that
silently re-points sends one session's input to another session's pane and tears
down the wrong window on cleanup — a cross-session failure that produces no
error at the point where it occurs.

Multiplexer backends must therefore append new windows rather than inserting
them at an index that shifts existing windows. Where a backend can only express
positional insertion, it must resolve and store an identifier that later
positional changes cannot invalidate.

#### Arena Mode (TUI Feature)

**Implementation Status**: ✅ **IMPLEMENTED** (February 2026) — Arena mode is a TUI-level feature activated from draft cards in the dashboard. It has no dedicated CLI subcommand; instead, it is controlled via the dashboard UI and configuration keys.

Arena mode launches two agents side by side on the same task for blind comparison and ELO-based ranking. See [ArenaMode.md](ArenaMode.md) for the full specification and [TUI-PRD.md § Arena Mode](TUI-PRD.md#arena-mode) for TUI-specific implementation.

**Configuration** (applies to both TUI and programmatic launches):

```toml
[agent]
# Non-interactive arena: agents run to completion on a single prompt (default: true).
arena-non-interactive = true
```

CLI equivalent (config key mapping): `--agent-arena-non-interactive <true|false>` or env var `AH_AGENT_ARENA_NON_INTERACTIVE`.

**Dashboard interaction** (no CLI subcommand):

- Arena mode is toggled via the `⚔ ARENA` button on draft cards in `ah tui dashboard`.
- Arena launch defaults to `SplitMode::Vertical` when no split mode is specified.
- Winner selection ("Keep Left" / "Keep Right") is done via mouse clicks or keyboard shortcuts within the dashboard.

⏳ **Planned**: A direct CLI launch path (`ah task --arena`) for scripted/CI arena comparisons is not yet implemented. Currently arena launches are only available through the TUI dashboard.

### 2) Tasks

The M18 REST CLI model is task-contained: a task owns one or more sessions, and
session/branch/snapshot operations are addressed by stable server IDs returned
from `POST /api/v1/tasks` or later list/show commands. The CLI does not infer a
remote REST session from a local branch name.

All REST-backed commands accept `--remote-server <URL>` or use the configured
remote server/base URL. `--json` is a global flag and returns the server payload
with stable field names.

#### ah task create

```text
ah task create [OPTIONS] [BRANCH_NAME]
              [--execution <auto|local|server>] [--remote-server <URL>]
```

Local task creation preserves the existing repository/task-file workflow.

##### Where the task runs

`ah task create` either launches the task through this machine's local task
manager or submits it to the Agent Harbor REST server (`POST /api/v1/tasks`).
**The decision is made from what the caller said — flags, environment,
configuration — and never from the prompt text.**

- `--remote-server <URL>` (or `AH_REMOTE_SERVER` / `AH_REST_BASE_URL`, or the
  `remote-server` configuration key, which
  [Configuration.md](Configuration.md) defines as the local-vs-remote switch)
  **names a server**. A named server is used for **any** prompt.
- `--execution auto` (the default) resolves to `server` when a server is named
  and to `local` when none is. **Local is the documented default for a plain
  `ah task create` on a machine with no configured server.**
- `--execution server` submits to the REST API even when no server is named; the
  local REST server is started or reused in that case. This is the form
  long-horizon campaign loops use (see
  `docs/contributors/how-to-run-issue-fixing-dogfooding-campaign-loops.md`).
- `--execution local` forces the local task manager, overriding a server named
  by environment or configuration. Combining it with an explicit
  `--remote-server <URL>` on the same command line is a **contradiction and is
  refused** — the CLI does not pick one silently.
- A named server that cannot be reached **fails the command**. There is no
  fall back to local execution: a caller who named a server and got a local run
  would have been told nothing went wrong.
- `--dry-run` prints the resolved route under `## Execution Route` before any
  mutation.

History: before M29 this routing was performed by a lowercase substring match of
the prompt against about seven phrases (`"dogfooding campaign"`, `"fix all
failing tests"`, `"repeated focused passes"`, …). Any other prompt ran locally
and `--remote-server` was silently ignored. That heuristic has been removed
rather than extended.

##### The task branch

`BRANCH_NAME` names the branch the task's work is **delivered on**. It is the
name the caller will look for afterwards, and the name `--push-to-remote`
publishes.

Internally a task's agent works on a session branch named after the session id,
allocated by [`ah branch create --task-id`](#ah-branch). That name is an
implementation detail: callers are not expected to discover it, and it is not
the contract.

Invariants:

- `BRANCH_NAME` **exists and contains the task's work** once the task reaches a
  terminal state. A caller who named a branch and later finds only task
  metadata on it has been told nothing went wrong while receiving nothing.
- `--push-to-remote` publishes `BRANCH_NAME` **only after** it carries the
  work. Publishing at creation time, before the agent has run, publishes an
  empty branch and is a defect rather than a race.
- Advancing `BRANCH_NAME` onto the session branch is a **fast-forward**. If it
  cannot fast-forward, the command reports the divergence rather than merging
  or force-updating: the caller's branch is never silently rewritten.
- Omitting `BRANCH_NAME` is supported; the session branch is then the only
  branch and no delivery step is implied.

> **Status — unimplemented, and the gap is load-bearing.** As of 2026-09
> nothing advances `BRANCH_NAME` onto the session branch, and the push path
> runs at _create_ time, before the agent starts. Two resolutions are open, and
> the choice spans the CLI, the daemon and the REST surface:
>
> 1. **Delivery-on-completion** (proposed): the session's terminal transition
>    fast-forwards `BRANCH_NAME`, and push moves to that point. This matches
>    what a caller typing a branch name expects and keeps one contract for both
>    local and remote execution.
> 2. **Session branch is the contract**: `BRANCH_NAME` becomes a base selector
>    only, the session branch is surfaced in the CLI output and the REST
>    payload, and `--push-to-remote` publishes that instead. Honest, but it
>    makes the caller learn a name they did not choose.
>
> Until this is settled, `--push-to-remote` is unreliable for `ah task create`.

##### Workspace allocation

Creating a task allocates **exactly one** workspace.

Determining _which_ provider and working-copy mode a task will use is a
**query**, answered from capability detection. It must not allocate: no
worktree, no snapshot, no mount, no daemon start, and no mutation of process
environment. Planning that allocates is indistinguishable from a leak, because
the caller holds no handle with which to release what it never asked for.

This follows the resource discipline in
[Task-Resource-Management](Task-Resource-Management.milestones.org): a durable
cleanup obligation is recorded **before** a resource is allocated. A resource
allocated by a planning step has no obligation recorded against it and is
therefore impossible to reclaim by construction.

`--fs-snapshots disable` resolves to in-place mode and keeps the caller's own
working copy — the single case in which no workspace is allocated at all.

#### ah ssh / ah winrm (SSH Remote Sessions)

```text
ah ssh <user@host[:port]> \
       [--key <PATH> | --password | --agent-auth] \
       [--os <linux|macos|windows>] \
       [--workdir <PATH>] \
       [--agentharborfs | --sandbox <PROFILE>] \
       [--starting-point <MODE|ID> | --from-snapshot <ID>] \
       --agent <AGENT> -- "<TASK>"

ah winrm <user@host> …            # Windows targets (WinRM transport)
ah task --remote <user@host> …    # retained alias for `ah ssh`
```

`ah ssh user@host[:port]` is the **primary remote entry point**. It runs the
agent **locally** while its filesystem operations and launched commands execute
on a **remote** Linux/macOS host reached over SSH. The remote host is the source
of truth for both files and process execution; the local machine contributes
only the agent process and the two interpose shims.

`ah winrm user@host` is the Windows/WinRM sibling. It shares the session model
and the mode knobs below, but the WinRM transport is currently **scaffolded
only**: it parses and resolves the target, and returns a documented
not-yet-implemented error when a session is opened. Full Windows execution lands
in M6.

**Default mode: in-place, no sandbox.** File ops and commands apply directly to
the remote's real filesystem under `--workdir` (default: the remote login
directory). No overlay, no workspace population.

| Flag                            | Meaning                                                                                                               |
| ------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `<user@host[:port]>`            | Remote target (positional). Port defaults to 22.                                                                      |
| `--key <PATH>`                  | Authenticate with the given SSH private key (maps to `AuthMethod::KeyFile`).                                          |
| `--password`                    | Authenticate with a password read from the `AH_REMOTE_PASSWORD` env var (never from argv).                            |
| `--agent-auth`                  | Authenticate via the running SSH agent (`SSH_AUTH_SOCK`).                                                             |
| `--os <OS>`                     | Remote OS hint (`linux`/`macos`/`windows`); probed when omitted.                                                      |
| `--workdir <PATH>`              | Remote working directory the session operates in (in-place root / overlay root).                                      |
| `--agentharborfs`               | Mode knob: select the AgentHarborFS overlay backend (copy-on-write + snapshots) instead of in-place.                  |
| `--sandbox <PROFILE>`           | Mode knob: select the sandboxed backend (overlay + named platform profile). See note below.                           |
| `--starting-point <MODE or ID>` | Managed starting-point selector. Rejected in in-place mode; explicitly deferred in remote AgentHarborFS/sandbox mode. |
| `--from-snapshot <ID>`          | Managed snapshot selector. Same remote boundary behavior as `--starting-point`.                                       |

**Mode knobs (off by default).** `--agentharborfs` runs the remote daemon with the
AgentHarborFS overlay; `--sandbox <profile>` selects the sandboxed backend. The two are
mutually exclusive. NOTE: `--sandbox` currently enables the overlay backend and
records the requested profile, but **applying the platform sandbox profile on the
remote is not yet implemented** — the session runs in overlay mode without the
profile, and a warning is emitted. Remote-side sandbox application is tracked for
a later milestone.

**Starting-point boundaries.** Remote project sessions are not generic SSH/WinRM
administration commands, and default in-place mode is not a managed dirty
starting point. With no selector, in-place mode means "use the existing remote
workdir." Supplying `--starting-point auto|clean|dirty|ID` or `--from-snapshot
ID` in in-place mode is rejected with a typed error. In remote `--agentharborfs` or
`--sandbox` mode, omitting a selector is accepted and recorded as an overlay
session with no managed starting point; explicit selectors are currently
deferred with a typed unsupported error that tells the user to omit the selector
or use local/VM/devcontainer managed starting points until remote AgentHarborFS
provider support is wired.

#### ah task --remote (alias)

`ah task --remote <user@host[:port]>` is retained as an **alias** for `ah ssh`:
it resolves to the same remote config (transport, host/auth, and the same
**in-place** default backend). Absent `--remote`, `ah task` behaves exactly as
before (local execution).

```text
ah task --remote <user@host[:port]> \
        [--remote-key <PATH> | --remote-password | --remote-agent] \
        [--remote-os <linux|macos|windows>] \
        [--remote-workdir <PATH>] \
        [--starting-point <MODE|ID> | --from-snapshot <ID>] \
        --agent <AGENT> --prompt "<TASK>"
```

| Flag                          | Meaning                                                                                    |
| ----------------------------- | ------------------------------------------------------------------------------------------ |
| `--remote <user@host[:port]>` | Remote SSH target. Switches the session into remote mode. Port defaults to 22.             |
| `--remote-key <PATH>`         | Authenticate with the given SSH private key (maps to `AuthMethod::KeyFile`).               |
| `--remote-password`           | Authenticate with a password read from the `AH_REMOTE_PASSWORD` env var (never from argv). |
| `--remote-agent`              | Authenticate via the running SSH agent (`SSH_AUTH_SOCK`).                                  |
| `--remote-os <OS>`            | Remote OS hint (`linux`/`macos`/`windows`); probed when omitted.                           |
| `--remote-workdir <PATH>`     | Remote working directory to root the session in.                                           |

Auth precedence (both `ah ssh` and `ah task --remote`): an explicit auth flag
wins; otherwise the `[remote]` config default; otherwise a key file if one is
available; otherwise the SSH agent.

Config-schema defaults (mirroring the flags) live under `[remote]` for
non-interactive use:

```toml
[remote]
target = "user@host:22"   # default --remote
key = "~/.ssh/id_ed25519"  # default --remote-key
auth = "key"               # key | password | agent
os = "linux"               # default --remote-os
workdir = "/home/user/work" # default --remote-workdir
```

Everything downstream of launch — branch creation, recording (`.ahr`), the
session socket, the dashboard TUI, `ah show-sandbox-execution`, and ACP followers
— is unchanged. See the how-to in
[`docs/guides/remote-sessions.md`](../../docs/guides/remote-sessions.md) and the
design in [`SSH-Remote-Sessions.md`](SSH-Remote-Sessions.md).

#### ah task get/sessions

```text
ah task get [TASK_ID] [--remote-server <URL>]
ah task sessions <TASK_ID> [--remote-server <URL>]
```

With `TASK_ID`, `get` calls `GET /api/v1/tasks/{id}`. Without a task ID, it
retains the legacy local prompt/workflow rendering behavior. `sessions` lists
the session DAG contained by a task.

#### ah task pause/resume/stop/cancel/diff

```text
ah task pause <TASK_ID> [--reason <TEXT>] [--remote-server <URL>]
ah task resume <TASK_ID> [--message <TEXT>] [--remote-server <URL>]
ah task stop <TASK_ID> [--remote-server <URL>]
ah task cancel <TASK_ID> [--remote-server <URL>]
ah task diff <TASK_ID> [--remote-server <URL>]
```

Lifecycle commands fan out through the REST task endpoints and return affected,
skipped, and failed sessions. `diff` is supported only for the deprecated
task-level diff endpoint; prefer `ah snapshot diff`, `ah branch diff`, or
`ah session diff`.

### 4.2) Legacy Local Session Notes

The following historical notes describe local session ideas and older command
shapes. They are not the REST containment model. The implemented M18 REST
session commands are listed in [3) Sessions](#3-sessions); planned/local-only
commands are explicitly annotated in the CLI/REST parity table above.

Sessions are contained by tasks. The CLI requires explicit server session IDs
for REST operations and does not default to the "most recent local session" for
remote commands.

#### ah session list/show/logs/prompt

```text
ah session list [--task <TASK_ID>] [--status <STATUS>] [--remote-server <URL>]
ah session show <SESSION_ID> [--remote-server <URL>]
ah session logs <SESSION_ID> [-f|--follow] [--tail <N>] [--remote-server <URL>]
ah session prompt <SESSION_ID> --message <TEXT> [--operation-id <ID>] [--as <PARTICIPANT>] [--remote-server <URL>]
ah session prompt <SESSION_ID> --message-file <FILE> [--operation-id <ID>] [--as <PARTICIPANT>] [--remote-server <URL>]
ah session participants <SESSION_ID> [--remote-server <URL>]
```

`show` has alias `get`, and `logs` has alias `tail`. If neither prompt input
flag is supplied, `prompt` reads stdin and posts to
`POST /api/v1/sessions/{id}/prompt`.

`--operation-id <ID>` supplies the stable durable operation identifier returned
by the prompt API. Reusing it with the exact same prompt and attribution safely
reports the existing delivery state; reusing it with any changed payload is a
conflict.

`--as <PARTICIPANT>` (alias `--on-behalf-of <USER>`) attributes the delivered
message to a specific [participant](Multi-Participant-Sessions.md) — e.g. a bridge
relaying a channel user, or a manager tool — instead of the authenticated caller.
The server authorizes the claimed identity against the caller's credential (a
capability grant or the caller's own identity); it is the CLI form of the REST
`from` field. Omitting it attributes the message to the caller, unchanged.
`ah session participants` lists the live roster (viewers, suggesters, drivers,
agents) via `GET /api/v1/sessions/{id}/participants`.

#### ah session share

```text
ah session share <SESSION_ID> [--mode view|suggest|drive] [--scope anyone-with-link|signed-in|org-members] [--ttl <DURATION>] [--copy] [--yes] [--remote-server <URL>]
ah session share list <SESSION_ID> [--remote-server <URL>]
ah session share revoke <SESSION_ID> (--link <LINK_ID> | --all) [--remote-server <URL>]
```

`ah session share` mints (or reuses) a share for a session and prints its
**permalink** to stdout — the CLI form of the WebUI top-bar Share control (see
[Session Sharing](Session-Sharing.md#sharing-from-the-cli-and-tui)). The default
`--mode` is `view`; `suggest` grants moderated (suggest-and-approve) driving and
`drive` grants collaborative driving. `--scope` (default from the server's
`sharing.default-scope`) selects who may open the link and is gated by the tenant
policy — a scope broader than `sharing.max-scope` is refused with an audited error.
`--ttl` sets the expiry (e.g. `1h`, `24h`, `7d`, or `none`). `--copy` also places
the permalink on the clipboard when one is available. Minting an `anyone-with-link`
share requires `--yes` (or an interactive confirmation), matching the WebUI's
first-time per-scope confirmation.

The permalink origin is resolved from the server's `service-base-url` /
`sharing.share-base-url`, so a self-hosted server prints links under its own domain.
Minting posts to `POST /api/v1/sessions/{id}/shares`; `list` reads
`GET /api/v1/sessions/{id}/shares`; `revoke` calls
`DELETE /api/v1/sessions/{id}/shares/{link}`.

#### ah session view

```text
ah session view <SESSION_ID>
                [--session-socket <PATH>] [--id <EXECUTION_ID>]
                [--remote-via-daemon] [--daemon-socket <PATH>]
                [--predict <auto|always|never>] [--predict-threshold-ms <MS>]
                [--remote-server <URL>]
```

`ah session view` opens the **interactive native session viewer** over a live
**in-process follower** attached to the target session's recorder session
socket. Connecting to a session — shared or local — is the same operation as
attaching a second follower to a local session: the native PTY-passthrough
viewer's byte source is the follower
(`show_execution::run_follower_with_options`), so live output is inherent (there
is no `--follow` flag) and keys typed while the native view is active are
encoded and forwarded to the remote agent's PTY. History navigation uses the
viewer's scroll/scrollback path. Press <kbd>F4</kbd> to switch to the Agent
Activity view and back; <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Q</kbd> detaches.

Transport selection:

- **Direct UDS (default).** The session socket is either given explicitly with
  `--session-socket <PATH>` or discovered under
  `$XDG_RUNTIME_DIR/ah-sess/<short-session-id>/` (the per-execution socket is
  `<execution-id>.sock`; `--id` disambiguates when several executions are
  present, otherwise the most-recently-modified socket is used).
- **Daemon tunnel (`--remote-via-daemon`).** Opens a tunnel through the local
  `ah daemon`'s control socket (requires `--id`; the daemon socket defaults to
  `$AH_DAEMON_SOCKET` or `--daemon-socket`). The daemon resolves the
  session-socket path and bridges bytes; the cross-machine executor leg (QUIC)
  remains a documented stub.

`--predict`/`--predict-threshold-ms` control predictive local echo, exactly as
for `ah show-sandbox-execution`.

Independently of the transport, the REST client resolved from `--remote-server`
(or the configured remote) is threaded into the viewer as the live **Share
popup** seam, so the in-TUI Share control
(<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>S</kbd>) mints, lists, and revokes share
links live against the server for this session — the TUI counterpart of
`ah session share` (see [Session Sharing](Session-Sharing.md#sharing-from-the-cli-and-tui)).

#### ah session pause/resume/stop/cancel

```text
ah session pause <SESSION_ID> [--reason <TEXT>] [--remote-server <URL>]
ah session resume <SESSION_ID> [--remote-server <URL>]
ah session stop <SESSION_ID> [--reason <TEXT>] [--remote-server <URL>]
ah session cancel <SESSION_ID> [--reason <TEXT>] [--remote-server <URL>]
```

`resume --message` is explicitly planned, not implemented: the current REST
resume endpoint has no message body. Resume first, then use `ah session prompt`.

#### ah session files/file/diff

```text
ah session files <SESSION_ID> [--status <STATUS>] [--path <PATTERN>] [--snapshot <SNAPSHOT_ID>] [--remote-server <URL>]
ah session file <SESSION_ID> <PATH> [--snapshot <SNAPSHOT_ID>] [--remote-server <URL>]
ah session diff <SESSION_ID> [PATH] [--snapshot <SNAPSHOT_ID>] [--context <N>] [--remote-server <URL>]
```

These commands use snapshot-backed REST file and diff endpoints. The CLI prints
server unified diffs; split and HTML renderers remain planned UI work.

#### ah session timeline/time travel/branching

```text
ah session timeline <SESSION_ID> [--remote-server <URL>]
ah session snapshots <SESSION_ID> [--branchable <BOOL>] [--limit <N>] [--remote-server <URL>]
ah session snapshot <SESSION_ID> [--label <TEXT>] [--description <TEXT>] [--remote-server <URL>]
ah session moment <SESSION_ID> [--label <TEXT>] [--description <TEXT>] [--type <TYPE>] [--remote-server <URL>]
ah session seek <SESSION_ID> [--ts <SECONDS> | --fs-snapshot <ID> | --snapshot <ID> | --moment <ID>] [--remote-server <URL>]
ah session branch <SESSION_ID> [--snapshot <ID> | --moment <ID>] [--name <NAME>] [--message <TEXT>] [--remote-server <URL>]
ah session branch-from-session <SESSION_ID> [--ts <SECONDS> | --fs-snapshot <ID> | --snapshot <ID> | --moment <ID>] [--name <NAME>] [--message <TEXT>] [--auto-summarize <BOOL>] [--remote-server <URL>]
ah session branches <SESSION_ID> [--remote-server <URL>]
ah session summarize <SESSION_ID> [--prompt <TEXT>] [--max-length <N>] [--style <STYLE>] [--remote-server <URL>]
ah session recording <SESSION_ID> [--start-time <SECONDS>] [--end-time <SECONDS>] [--remote-server <URL>]
```

These commands reflect the current M10-M12 timeline and time-travel REST
surface. They fork sessions from stable moments/snapshots rather than reviving
older PR #420 local-session shapes.

`ah session attach <SESSION_ID>` and `ah session run <SESSION_ID> <PROCESS>` are
local-only ideas tied to a terminal multiplexer or namespace launcher. They do
not currently have REST endpoints or implemented top-level CLI commands.

### 2.1) Scheduled Tasks

Scheduled Tasks are regular Agent Harbor tasks whose execution is triggered
automatically on a schedule (cron expression, ISO 8601 interval, or RRULE
subset). Every option that controls **how** a task runs is reusable from
`ah task create`; the scheduling layer adds the trigger.

See [Scheduled-Tasks.md](Scheduled-Tasks.md) for the full semantics
(timezone handling, jitter, concurrency policy, misfire policy, history
retention) and the run-history data model.

#### ah task --schedule

```text
ah task --schedule <SPEC> [SCHEDULING_OPTIONS] [TASK_OPTIONS] [BRANCH_NAME]
```

When `--schedule` is provided, `ah task` creates a **Scheduled Task** record
(POST `/api/v1/scheduled-tasks`) rather than launching a one-off task. All
other `ah task` flags (prompt, agent, sandbox profile, workspace, fleet,
delivery, etc.) carry over to the stored `task_spec` and are reused on each
scheduled run.

**SCHEDULING OPTIONS** (S.8 ships the underscored aliases first; the
short forms are reserved for parity with the spec and will become
aliases in a future revision):

| Flag                              | Description                                                                                                                | Default             |
| --------------------------------- | -------------------------------------------------------------------------------------------------------------------------- | ------------------- |
| `--schedule <SPEC>`               | Schedule spec: cron, `every:<SECS>` interval, or `rrule:<RULE>` form. See examples below.                                  | (required)          |
| `--schedule-timezone <IANA>`      | IANA timezone (e.g. `Europe/Berlin`). Applies to cron and RRULE schedules.                                                 | `UTC`               |
| `--schedule-jitter <SECS>`        | Random offset added to each computed fire time. Deterministic per (task, base-time) pair.                                  | `0`                 |
| `--schedule-concurrency <POLICY>` | Concurrency policy: `allow` (default), `forbid`, or `replace`.                                                             | `allow`             |
| `--schedule-misfire <POLICY>`     | Misfire policy: `runonce` (default) or `runall:<WINDOW_SECS>`.                                                             | `runonce`           |
| `--schedule-timeout-secs <SECS>`  | Per-task timeout (S.8): the Runner cancels in-flight runs that exceed this and records `Failed(reason="Timeout")`.         | unset (no timeout)  |
| `--schedule-notify-on-failure`    | Emit a `ScheduledTaskFailed` Notification Routing notification on terminal Failed transitions (S.8).                       | off                 |
| `--schedule-name <NAME>`          | Scheduled task display name; the host enforces uniqueness within the tenant. Defaults to the positional `BRANCH` argument. | derived from BRANCH |

**SPEC syntax**:

- **Cron** (5-field POSIX): `"0 * * * *"`, `"15 9 * * 1-5"`, `"@daily"`,
  `"@hourly"`.
- **Interval** (ISO 8601 duration): `"PT2H"`, `"PT30M"`, `"P1D"`.
- **RRULE** (RFC 5545 subset): `"FREQ=WEEKLY;BYDAY=MO"`,
  `"FREQ=MONTHLY;BYDAY=1MO;BYHOUR=9"`.
- **Natural-language hint**: `"every hour"`, `"every weekday at 9am"`.
  The CLI translates this via the server's
  `POST /api/v1/scheduled-tasks/validate-schedule` endpoint before saving.

**Examples**:

```bash
# Every hour, marketing hashtag scan (delegated agent)
$ ah task --schedule "0 * * * *" \
    --prompt "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md" \
    --delegated-agent acme-mastodon-growth \
    --name marketing-hashtag-hourly

# Daily summary at 9am Berlin time
$ ah task --schedule "0 9 * * *" --timezone "Europe/Berlin" \
    --prompt "Summarize yesterday's product news from the configured RSS feeds and post a Markdown digest." \
    --agent claude --model sonnet \
    --name daily-news-summary-berlin

# Periodic competitor site visit, every 2 hours with 5-minute jitter
$ ah task --schedule "PT2H" --jitter 300 \
    --prompt "Visit the configured competitor URLs; surface relevant headlines for the operator's review queue." \
    --agent claude \
    --concurrency replace \
    --name competitor-headlines-2h

# Weekly Monday morning report (RRULE)
$ ah task --schedule "FREQ=WEEKLY;BYDAY=MO;BYHOUR=9" --timezone "Europe/London" \
    --prompt "Generate the weekly engineering status report." \
    --name weekly-status-monday
```

#### ah scheduled-task

```text
ah scheduled-task list   [--workspace <NAME>] [--paused <BOOL>] [--include-disabled] [--remote-server <URL>]
ah scheduled-task show   <ID> [--remote-server <URL>]
ah scheduled-task pause  <ID> [--remote-server <URL>]
ah scheduled-task resume <ID> [--remote-server <URL>]
ah scheduled-task trigger <ID> [--override-prompt <TEXT>] [--remote-server <URL>]
ah scheduled-task delete <ID> [--remote-server <URL>]
ah scheduled-task runs   <ID> [--state <STATE>] [--since <TS>] [--limit <N>] [--remote-server <URL>]
ah scheduled-task cancel-run <ID> <RUN_ID> [--remote-server <URL>]
```

- `list` / `show` mirror the REST `GET /api/v1/scheduled-tasks` and
  `GET /api/v1/scheduled-tasks/{id}` shapes. `show` includes the next 5
  computed fire times in the configured timezone.
- `pause` / `resume` toggle the row's `paused` flag. Resuming does NOT
  catch up fires missed while paused (catch-up only applies to host
  downtime per the misfire policy).
- `trigger` fires the schedule immediately; subject to the configured
  `concurrency_policy`. `--override-prompt` runs the trigger once with a
  one-off prompt without editing the stored `task_spec`.
- `delete` soft-deletes (status flips to `Disabled`); the row remains
  visible via `--include-disabled` for audit.
- `runs` returns the persistent run history.
- `cancel-run` cancels an in-flight run via the regular task-cancel path.

### 4) Snapshots, Branches, Feedback, and Manager Channels

#### ah snapshot

```text
ah snapshot list [--workspace-path <PATH> | --session <SESSION_ID> | --branch <BRANCH_ID>] [--remote-server <URL>]
ah snapshot create [--workspace-path <PATH> | --session <SESSION_ID> | --branch <BRANCH_ID>] [--name <TEXT>] [--remote-server <URL>]
ah snapshot show <SNAPSHOT_ID> [--remote-server <URL>]
ah snapshot delete <SNAPSHOT_ID> [--remote-server <URL>]
ah snapshot diff <SNAPSHOT_ID> <AGAINST_SNAPSHOT_ID> [--remote-server <URL>]
```

#### ah branch

`ah branch` is the **provider-agnostic** entry point for creating, inspecting,
and reclaiming isolated branches/workspaces. `create` provisions an isolated
working copy (using **any** snapshot provider — ZFS, Btrfs, Git worktrees,
AgentHarborFS, …) and reports where the agent should run plus how to reclaim it
later; `list`/`show`/`diff`/`file`/`delete` inspect and manage existing
branches. It works locally (against the local state DB and the selected
snapshot provider) and, when `--remote-server` is given, against a server's
`/api/v1/branches` endpoints. Every subcommand accepts `--json` for
machine-readable output.

> **Supersedes `ah agent workspace prepare`.** `ah branch create` subsumes every
> use case of the former `ah agent workspace prepare` (provider selection,
> working-copy mode, `--cwd`, `--task-id`, `--json`, and the `exec_path` +
> `cleanup_token` output contract). `ah agent workspace prepare` has been
> **removed** — see [its migration note](#ah-agent-workspace-prepare).

```text
ah branch create [--from-snapshot <SNAPSHOT_ID>] [--name <NAME>]
                 [--fs-snapshots <auto|git|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-fskit|disable>]
                 [--working-copy <auto|cow-overlay|worktree|in-place>]
                 [--cwd <PATH>] [--task-id <ID>] [--exec <CMD>...]
                 [--session <SESSION_ID>] [--remote-server <URL>] [--json]
ah branch list   [--workspace-path <PATH>] [--session <SESSION_ID>] [--remote-server <URL>] [--json]
ah branch show   <BRANCH_ID> [--remote-server <URL>] [--json]
ah branch delete <BRANCH_ID> [--remote-server <URL>] [--json]
ah branch diff   <BRANCH_ID> [--remote-server <URL>] [--json]
ah branch file   <BRANCH_ID> <PATH> [--remote-server <URL>] [--json]
```

**`ah branch create`** provisions an isolated branch/workspace and, by default,
prints where it is and how to reclaim it (it does **not** spawn a shell — it is
the script-first primitive; use `--exec`, or `ah agent branch`, to run
something inside it):

- **Provider & working-copy selection** — `--fs-snapshots` picks the snapshot
  provider via the standard
  [FS Snapshot Provider Selection](CLI-FS-Snapshot-Provider-Selection.md)
  algorithm; `--working-copy` picks the isolation mode (`cow-overlay`,
  `worktree`, `in-place`, or `auto`). Both default to `auto` and fall back to
  the `fs-snapshots` / `working-copy` config keys.
- **Source** — `--cwd` selects the repository/directory to branch from
  (default: current directory); `--from-snapshot` branches from a specific
  snapshot instead of the live working copy.
- **Task branch** — `--task-id <ID>` creates/checks-out a git branch named
  `<ID>` inside the prepared workspace (per-task isolation + PR tracking),
  exactly as the former `ah agent workspace prepare --task-id` did.
- **Run inside** — `--exec <CMD>...` runs a command inside the freshly created
  branch (cwd = `exec_path`) instead of just reporting the path.
- **Lifecycle hooks** — the repo's `[branch] pre-create` command runs on the
  host (in the source workspace) **before** allocation, and `[branch]
post-create` runs **inside** the new branch **after** allocation to bootstrap
  it. Because these can come from untrusted repo scope they are trust-tiered
  and consent-gated — see
  [Configuration → `[branch]`](Configuration.md#branch-section).
- **Resource obligation** — a durable cleanup obligation is recorded in the
  resource-intent ledger **before** the resource is allocated (R1), so an
  interrupted create never leaks; `ah branch delete` discharges it only after
  the resource is confirmed gone (R2). See
  [Task-Resource-Management.md](Task-Resource-Management.md).

**Output.** With `--json`, `create` emits the machine-readable contract task
managers consume — identical to the former `ah agent workspace prepare --json`
plus `branch_id`:

```json
{
  "branch_id": "br_9f3a…",
  "exec_path": "/path/to/workspace",
  "working_copy": "cow_overlay",
  "provider": "zfs",
  "cleanup_token": "zfs:ah_12345_67890",
  "task_branch": "my-task-123"
}
```

- `exec_path` — the directory agent processes (agent, lazygit, editors) `cwd`
  into.
- `cleanup_token` — provider-prefixed teardown handle. It is a convenience
  mirror of the durable ledger obligation, **not** the sole record: a crashed
  caller's branch is still reclaimed by the reaper even if the token is lost.

**Stacking with `ah agent sandbox` and `ah <agent>`.** `ah branch` composes with
process isolation and agent launchers just as `ah agent branch` does — a branch
(filesystem isolation) + a sandbox (process isolation) + the agent:

- _Interactively / stacked_: `ah branch create --exec bash` (or entering the
  branch) exports `AH_BRANCH_ID`; a nested `ah agent sandbox -- …` or
  `ah <agent>` auto-detects it and runs inside the same branch — no explicit
  `--branch` needed.
- _Programmatically_: a task manager reads `exec_path` from `--json`, sets it as
  the working directory, and launches `ah <agent>` / `ah agent sandbox` there.

This stacking (and the branch's isolation + cleanup obligations) is exercised by
the Task-Resource-Management **M14** branch isolation + cleanup integration
tests.

`list`/`show`/`diff`/`file`/`delete` inspect and manage existing branches;
`file` previews bytes from the branch head snapshot and includes a `text` field
in JSON output when the content is valid UTF-8.

#### ah feedback

```text
ah feedback list --task <TASK_ID> [--status <STATUS>] [--type <TYPE>] [--session <SESSION_ID>] [--remote-server <URL>]
ah feedback show <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback respond <FEEDBACK_ID> --task <TASK_ID> (--text <TEXT> | --response-json <JSON> | --response-file <FILE>) [--comment <TEXT>] [--remote-server <URL>]
ah feedback withdraw <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback content list <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback content get <FEEDBACK_ID> <PATH> --task <TASK_ID> [--remote-server <URL>]
ah feedback content put <FEEDBACK_ID> <PATH> --task <TASK_ID> --file <FILE> [--content-type <TYPE>] [--remote-server <URL>]
ah feedback content delete <FEEDBACK_ID> <PATH> --task <TASK_ID> [--remote-server <URL>]
```

These commands use the M17 feedback request, response, and content endpoints.

#### ah manager

```text
ah manager status [--remote-server <URL>]
ah manager channels [--remote-server <URL>] list
ah manager channels [--remote-server <URL>] create --type <TYPE> [--config KEY=VALUE ...]
ah manager channels [--remote-server <URL>] show <CHANNEL_ID>
ah manager channels [--remote-server <URL>] update <CHANNEL_ID> [--type <TYPE>] [--config KEY=VALUE ...]
ah manager channels [--remote-server <URL>] delete <CHANNEL_ID>
ah manager channels [--remote-server <URL>] test <CHANNEL_ID>
```

Only the manager status and channel endpoints listed above are implemented for
REST in M18. SDK-scoped manager APIs planned for M19 are not exposed here.

##### Joining a chat network (Telegram / Slack / Discord)

The chat-network commands below let an authenticated user bind their AH
identity to a personal chat with the platform bot, or bind a group room
to a workspace. Telegram is shipped first; Slack and Discord land later
as additional `--network` values with identical CLI shape. The
underlying routing model is described in
[External-Conversation-Routing.md](External-Conversation-Routing.md).

```text
ah manager join <NETWORK> [--remote-server <URL>] [--tenant <TENANT_ID>] [--print-url]
ah manager bindings list   [--network <NETWORK>] [--remote-server <URL>]
ah manager bindings revoke <BINDING_ID> [--remote-server <URL>]
ah manager rooms list      [--network <NETWORK>] [--remote-server <URL>]
ah manager rooms show      <ROOM_BINDING_ID> [--remote-server <URL>]
ah manager rooms invite    <NETWORK> --workspace <WORKSPACE_ID> [--remote-server <URL>]
ah manager rooms revoke    <ROOM_BINDING_ID> [--remote-server <URL>]
```

`<NETWORK>` is one of `telegram`, `slack`, `discord` (forward-looking;
only `telegram` is shipped today).

**`ah manager join <network>`** — request a connect URL for a private
chat between the running user and the platform bot.

- Mints (or re-mints if expired) a short-lived signed start-token.
- Prints the network-specific deep link to stdout. For Telegram this
  is `https://t.me/<BotUsername>?start=<jwt>`; for Slack/Discord the
  shape comes from the relevant `ConversationalChannel` impl.
- **Idempotent** — re-running `ah manager join <network>` while an
  unconsumed token already exists prints the same URL. After the user
  follows the link and the bot consumes the token, subsequent runs
  detect the existing `chat_user_bindings` row and print an
  "already connected" message that links to
  `ah manager status --network <network>` for binding info. Use
  `--print-url` to force re-printing the network's "open existing
  chat" URL (Telegram: `https://t.me/<BotUsername>`) instead.
- If the user belongs to more than one tenant and `--tenant` is not
  given, the CLI lists their tenants and prompts for a choice;
  scriptable use cases should pass `--tenant`.

**`ah manager bindings list/revoke`** — manage _per-user private-chat_
bindings (the `chat_user_bindings` table). `revoke` cleanly disconnects
a user from a chat network for one tenant; subsequent `join` re-mints a
fresh token.

**`ah manager rooms invite <network> --workspace <ws>`** — mints a
room-bind token for a specific workspace and prints the network's
"add the bot then run `/connect <token>`" instructions. Used by
Flow A in [External-Conversation-Routing.md](External-Conversation-Routing.md). Flow B
(bot-driven `/connect` selection from inside the room) needs no CLI
companion — it's a chat-side operation.

**`ah manager rooms list/show/revoke`** — manage _per-workspace
group-chat_ bindings (the `chat_room_bindings` table). Workspace admins
use `revoke` to disconnect a room.

###### Examples

```text
# Set up Telegram for myself (private chat).
$ ah manager join telegram
Open this link to start chatting with the agent:
https://t.me/AgentHarborBot?start=eyJhbGc...

$ ah manager join telegram          # idempotent re-run
You are already connected on Telegram (tenant=acme).
Open your existing chat: https://t.me/AgentHarborBot

# Connect a group room to a workspace (admin operation).
$ ah manager rooms invite telegram --workspace acme/web
Token: eyJhbGc... (valid for 1h, single-use)
Next steps:
  1. Add @AgentHarborBot to your Telegram group.
  2. In the group, send: /connect eyJhbGc...

# Audit
$ ah manager rooms list
ID    NETWORK   WORKSPACE   PLATFORM_CHAT_ID   BOUND_AT             BOUND_BY
r-21  telegram  acme/web    -1001234567890     2026-06-02 14:11 UTC alice@acme

$ ah manager rooms revoke r-21
Revoked binding r-21.  The bot will leave the room on next inbound.
```

###### Operator overrides (channel CRUD vs. user-facing onboarding)

The `ah manager channels` commands earlier in this section operate on
the _bot itself_ (token, transport mode, public URL) and are used by
the tenant owner / operator. The `ah manager join` / `bindings` /
`rooms` commands operate on _identity bindings_ and are used by every
team member. The two surfaces don't overlap: a tenant admin uses
`channels` to set up a branded bot once, then each user uses `join` to
connect themselves to it.

#### CLI/REST parity table

This table is parsed by `verify_cli_rest_parity`. Commands marked `planned`
must include a note and are not treated as implemented mappings.

<!-- CLI_REST_PARITY:BEGIN -->

| Status      | Endpoint                                                | Command                                                                     | Notes                                                                                      |
| ----------- | ------------------------------------------------------- | --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| planned     | POST /api/v1/tasks                                      | ah task create --remote-server <URL>                                        | Direct CLI remote task creation is not wired in M18                                        |
| implemented | GET /api/v1/tasks/{id}                                  | ah task get <TASK_ID>                                                       | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/sessions                         | ah task sessions <TASK_ID>                                                  | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/pause                           | ah task pause <TASK_ID>                                                     | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/resume                          | ah task resume <TASK_ID>                                                    | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/stop                            | ah task stop <TASK_ID>                                                      | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}                               | ah task cancel <TASK_ID>                                                    | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/diff                             | ah task diff <TASK_ID>                                                      | Deprecated task-level diff                                                                 |
| implemented | GET /api/v1/sessions                                    | ah session list                                                             | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}                               | ah session show <SESSION_ID>                                                | Alias ah session get                                                                       |
| implemented | GET /api/v1/sessions/{id}/logs                          | ah session logs <SESSION_ID>                                                | Alias ah session tail                                                                      |
| implemented | POST /api/v1/sessions/{id}/prompt                       | ah session prompt <SESSION_ID> --message <TEXT>                             | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/pause                        | ah session pause <SESSION_ID>                                               | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/resume                       | ah session resume <SESSION_ID>                                              | Message injection is separate                                                              |
| implemented | POST /api/v1/sessions/{id}/stop                         | ah session stop <SESSION_ID>                                                | -                                                                                          |
| implemented | DELETE /api/v1/sessions/{id}                            | ah session cancel <SESSION_ID>                                              | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files                         | ah session files <SESSION_ID>                                               | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files/content/{path}          | ah session file <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff                          | ah session diff <SESSION_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff/{path}                   | ah session diff <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/timeline                      | ah session timeline <SESSION_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/fs-snapshots                  | ah session snapshots <SESSION_ID>                                           | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/fs-snapshots                 | ah session snapshot <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/moments                      | ah session moment <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/seek                         | ah session seek <SESSION_ID>                                                | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/branch                       | ah session branch <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/session-branch               | ah session branch-from-session <SESSION_ID>                                 | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/branches                      | ah session branches <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/summarize                    | ah session summarize <SESSION_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/recording                     | ah session recording <SESSION_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/snapshots                                   | ah snapshot list                                                            | -                                                                                          |
| implemented | POST /api/v1/snapshots                                  | ah snapshot create                                                          | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}                              | ah snapshot show <SNAPSHOT_ID>                                              | -                                                                                          |
| implemented | DELETE /api/v1/snapshots/{id}                           | ah snapshot delete <SNAPSHOT_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}/diff                         | ah snapshot diff <SNAPSHOT_ID> <AGAINST>                                    | against is a query parameter                                                               |
| implemented | GET /api/v1/branches                                    | ah branch list                                                              | -                                                                                          |
| implemented | POST /api/v1/branches                                   | ah branch create --from-snapshot <SNAPSHOT_ID>                              | -                                                                                          |
| implemented | GET /api/v1/branches/{id}                               | ah branch show <BRANCH_ID>                                                  | -                                                                                          |
| implemented | DELETE /api/v1/branches/{id}                            | ah branch delete <BRANCH_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/diff                          | ah branch diff <BRANCH_ID>                                                  | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/files/{path}                  | ah branch file <BRANCH_ID> <PATH>                                           | -                                                                                          |
| planned     | PUT /api/v1/branches/{id}/files/{path}                  | ah branch file put <BRANCH_ID> <PATH>                                       | REST endpoint is implemented; CLI write command is not wired in M18                        |
| planned     | DELETE /api/v1/branches/{id}/files/{path}               | ah branch file delete <BRANCH_ID> <PATH>                                    | REST endpoint is implemented; CLI delete command is not wired in M18                       |
| planned     | POST /api/v1/branches/{id}/directories/{path}           | ah branch mkdir <BRANCH_ID> <PATH>                                          | REST endpoint is implemented; CLI mkdir command is not wired in M18                        |
| planned     | POST /api/v1/branches/{id}/moves                        | ah branch mv <BRANCH_ID> <FROM> <TO>                                        | REST endpoint is implemented; CLI move command is not wired in M18                         |
| implemented | GET /api/v1/agentharborfs/blobs/{algorithm}/{hash}      | none                                                                        | CAS blob fetch; `algorithm=b3` supported                                                   |
| implemented | GET /api/v1/agentharborfs/branches/{id}/manifest        | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/manifest       | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/branches/{id}/ahr             | none                                                                        | Exports branch head as snapshot-carrying AHR; supports `includeSnapshot`                   |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/ahr            | none                                                                        | Exports snapshot as snapshot-carrying AHR; supports `includeSnapshot`                      |
| implemented | GET /api/v1/agentharborfs/branches/{id}/status          | none                                                                        | Local/import materialization, fetch progress, and import evidence                          |
| implemented | POST /api/v1/agentharborfs/imports                      | none                                                                        | Loopback `agent-harbor://fs/branch/{bid}?host=...` import; returns mount path              |
| implemented | POST /api/v1/agentharborfs/imports/ahr                  | ah agent record import <FILE.ahr>                                           | Imports AHR snapshot payload and returns mount path                                        |
| implemented | DELETE /api/v1/agentharborfs/imports/{id}               | none                                                                        | Removes local import mount and releases CAS pins                                           |
| implemented | POST /api/v1/agentharborfs/branches/{id}/prefetch       | none                                                                        | Warms imported branch blobs with prefix/glob/limit filters                                 |
| implemented | GET /api/v1/tasks/{id}/feedback                         | ah feedback list --task <TASK_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}                   | ah feedback show <FEEDBACK_ID> --task <TASK_ID>                             | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/feedback/{fid}/respond          | ah feedback respond <FEEDBACK_ID> --task <TASK_ID>                          | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}                | ah feedback withdraw <FEEDBACK_ID> --task <TASK_ID>                         | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content           | ah feedback content list <FEEDBACK_ID> --task <TASK_ID>                     | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content/{path}    | ah feedback content get <FEEDBACK_ID> <PATH> --task <TASK_ID>               | -                                                                                          |
| implemented | PUT /api/v1/tasks/{id}/feedback/{fid}/content/{path}    | ah feedback content put <FEEDBACK_ID> <PATH> --task <TASK_ID> --file <FILE> | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}/content/{path} | ah feedback content delete <FEEDBACK_ID> <PATH> --task <TASK_ID>            | -                                                                                          |
| implemented | GET /api/v1/manager/status                              | ah manager status                                                           | -                                                                                          |
| implemented | GET /api/v1/manager/channels                            | ah manager channels list                                                    | -                                                                                          |
| implemented | POST /api/v1/manager/channels                           | ah manager channels create --type <TYPE>                                    | -                                                                                          |
| implemented | GET /api/v1/manager/channels/{id}                       | ah manager channels show <CHANNEL_ID>                                       | -                                                                                          |
| implemented | PATCH /api/v1/manager/channels/{id}                     | ah manager channels update <CHANNEL_ID>                                     | -                                                                                          |
| implemented | DELETE /api/v1/manager/channels/{id}                    | ah manager channels delete <CHANNEL_ID>                                     | -                                                                                          |
| implemented | POST /api/v1/manager/channels/{id}/test                 | ah manager channels test <CHANNEL_ID>                                       | -                                                                                          |
| planned     | POST /api/v1/chat/start-tokens                          | ah manager join <NETWORK>                                                   | Mints private-chat start-token; body carries network; see External-Conversation-Routing.md |
| planned     | GET /api/v1/chat/bindings                               | ah manager bindings list [--network <NETWORK>]                              | Lists current user's private-chat bindings across networks                                 |
| planned     | DELETE /api/v1/chat/bindings/{id}                       | ah manager bindings revoke <BINDING_ID>                                     | Revokes a private-chat binding                                                             |
| planned     | POST /api/v1/chat/room-tokens                           | ah manager rooms invite <NETWORK> --workspace <WS>                          | Mints group-binding token; body carries network + workspace                                |
| planned     | GET /api/v1/chat/rooms                                  | ah manager rooms list                                                       | Group-chat bindings index across networks                                                  |
| planned     | GET /api/v1/chat/rooms/{id}                             | ah manager rooms show <ROOM_BINDING_ID>                                     | Group-chat binding detail                                                                  |
| planned     | DELETE /api/v1/chat/rooms/{id}                          | ah manager rooms revoke <ROOM_BINDING_ID>                                   | Group-chat binding revoke                                                                  |
| planned     | POST /api/v1/chat/{network}/webhook/{secret}            | none                                                                        | Network → AH inbound delivery; secret resolves to a `manager_channels` row                 |
| implemented | GET /api/v1/manager/voice-descriptors                   | none                                                                        | REST metadata for future manager voice MCP/UI wiring                                       |
| implemented | GET /api/v1/sdk                                         | none                                                                        | TaskOrchestrationSDK capability discovery                                                  |
| implemented | POST /api/v1/tasks/{id}/sub-sessions                    | none                                                                        | TaskOrchestrationSDK task-scoped sub-session spawn                                         |
| implemented | GET /api/v1/tasks/{id}/loop-state                       | none                                                                        | TaskOrchestrationSDK loop-state read with ETag                                             |
| implemented | PUT /api/v1/tasks/{id}/loop-state                       | none                                                                        | TaskOrchestrationSDK loop-state write with If-Match                                        |
| implemented | POST /api/v1/tasks/{id}/milestones/append               | none                                                                        | TaskOrchestrationSDK milestone append                                                      |
| implemented | GET /api/v1/tasks/{id}/memory/{filename}                | none                                                                        | TaskOrchestrationSDK manager memory read                                                   |
| implemented | PUT /api/v1/tasks/{id}/memory/{filename}                | none                                                                        | TaskOrchestrationSDK manager memory replace                                                |
| implemented | POST /api/v1/tasks/{id}/memory/{filename}/append        | none                                                                        | TaskOrchestrationSDK manager memory append                                                 |
| implemented | POST /api/v1/tasks/{id}/memory/search                   | none                                                                        | TaskOrchestrationSDK manager memory search                                                 |
| implemented | POST /api/v1/manager/notifications                      | none                                                                        | TaskOrchestrationSDK outbound notification                                                 |
| planned     | none                                                    | ah session resume <SESSION_ID> --message <TEXT>                             | REST resume has no message body; use ah session prompt after resume                        |
| planned     | WS /api/v1/sessions/{id}/terminal                       | ah session attach <SESSION_ID>                                              | Cross-machine terminal attach; server mediates over the executor enrollment channel        |
| planned     | none                                                    | ah session run <SESSION_ID> <PROCESS>                                       | Local namespace process launch has no REST endpoint or CLI implementation in M18           |
| planned     | none                                                    | ah session diff --format split/html                                         | Current CLI prints server unified diffs only                                               |
| planned     | POST /api/v1/scheduled-tasks                            | ah task --schedule <SPEC>                                                   | Creates a ScheduledTask record; see Scheduled-Tasks.md                                     |
| planned     | GET /api/v1/scheduled-tasks                             | ah scheduled-task list                                                      | Tenant-scoped list                                                                         |
| planned     | GET /api/v1/scheduled-tasks/{id}                        | ah scheduled-task show <ID>                                                 | Includes next 5 fires                                                                      |
| planned     | PATCH /api/v1/scheduled-tasks/{id}                      | none                                                                        | Manager-agent tool only (no direct CLI update; use pause/resume/trigger)                   |
| planned     | DELETE /api/v1/scheduled-tasks/{id}                     | ah scheduled-task delete <ID>                                               | Soft delete (status=Disabled)                                                              |
| planned     | POST /api/v1/scheduled-tasks/{id}/pause                 | ah scheduled-task pause <ID>                                                | Sets paused=true; no further fires until resumed                                           |
| planned     | POST /api/v1/scheduled-tasks/{id}/resume                | ah scheduled-task resume <ID>                                               | Does NOT catch up pause-window fires                                                       |
| planned     | POST /api/v1/scheduled-tasks/{id}/trigger               | ah scheduled-task trigger <ID>                                              | Subject to concurrency_policy                                                              |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs                   | ah scheduled-task runs <ID>                                                 | Persistent run history                                                                     |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs/{run_id}          | none                                                                        | Run detail (covered by `runs` list)                                                        |
| planned     | POST /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel  | ah scheduled-task cancel-run <ID> <RUN_ID>                                  | Cancels in-flight run                                                                      |
| planned     | POST /api/v1/scheduled-tasks/validate-schedule          | none                                                                        | WebUI / TUI preview hook; CLI translates natural-language hints via this endpoint          |
| planned     | GET /api/v1/scheduled-tasks/{id}/next-fires             | none                                                                        | Surfaced inline by `ah scheduled-task show`                                                |

<!-- CLI_REST_PARITY:END -->

### 4.1) Legacy Local Task Creation Details

#### ah task

```text
ah task [OPTIONS] [BRANCH_NAME]

DESCRIPTION
  Create or continue an agent task in the current or specified repository. When
  [BRANCH_NAME] is omitted, behavior follows this spec: if already on an agent
  branch, a follow‑up task is recorded; otherwise a new branch name is required
  (via flag or prompt unless --non-interactive).

OPTIONS
  --prompt <TEXT>                    Use TEXT as the task prompt
  --prompt-file <FILE>               Read task prompt from FILE
  --repo <PATH|URL>                  Target repository path or URL
  --branch <NAME>                    Branch name for the task
  --agent <TYPE>[@VERSION]           Agent type and optional version (repeatable)
  --model <NAME>                     LLM model for the last --agent
  --instances <N>                    Instance count for the last --agent
  --sandbox <local|devcontainer|vm|disabled>
                                     Sandbox profile to use
  --devcontainer <PATH|TAG>          Devcontainer path or image/tag
  --labels k=v ...                   Key-value labels for the task
  --delivery <pr|branch|patch>       Delivery method for results
  --target-branch <NAME>             Target branch for delivery
  --browser-automation <true|false>  Enable/disable browser automation
  --browser-profile <NAME>           Browser profile to use
  --chatgpt-username <NAME>          ChatGPT username for Codex
  --codex-workspace <WORKSPACE>      Codex workspace identifier
  --workspace <NAME>                 Named workspace (cloud agents)
  --fleet <NAME>                     Fleet configuration name
  --yes                              Skip interactive prompts
  --push-to-remote <BOOL>            Automatically push to remote
  --dev-shell <NAME>                 Development shell name
  --create-task-files <yes|no>       Control creation of local task files (default: yes)
  --create-metadata-commits <yes|no> Control creation of metadata-only commits when task files are disabled (default: yes; implied yes when task files are enabled)
  --notifications <yes|no>          Enable/disable OS notifications on task completion (default: yes)
  --follow                           Launch TUI/WebUI (according to `ui` config) and focus on monitoring the newly created task
  --voice-input                      Record voice, transcribe+correct, use as task prompt
  --voice-prompt-file <FILE>         Use a pre-recorded audio file as the task prompt
  --dry-run                          Show execution plan (selected strategy, agent config,
                                     prompts) as markdown without creating or executing
                                     the task. Useful for previewing what ah task would do.
  --execution <auto|local|server>    Where the task runs (default: auto). See
                                     "Where the task runs" under `ah task create`. Routing
                                     never depends on the prompt text.
  --remote-server <URL>              Names the REST server to submit the task to; implies
                                     `--execution server` and is never silently ignored.
  --task-executor <ENGINE>           NOT IMPLEMENTED on `ah task` — the binary answers
                                     `unexpected argument '--task-executor'`. `ah task`
                                     implies the `agent-harbor` engine and exposes no flag
                                     to change it; the flag exists on `ah agent start`.
                                     The engine-derived `--auto-answer` default below is
                                     computed from that implied engine.
  --auto-answer <CATEGORIES>         Comma-separated set of interaction categories AH may
                                     answer automatically (via the Manager) instead of
                                     asking a human: questions, permissions, feedback,
                                     product-decisions, plus `all` / `none`. Default is
                                     engine-derived (see note). Maps to the Manager's
                                     ConsentBoundary; see Configuration.md and
                                     Agent-Question-Automation.md.
```

Notes:

- **Execution engine default (behavior change).** `ah task` now defaults `--task-executor` to
  `agent-harbor` (the orchestrated long-horizon engine), not `native` as before. The same
  default applies to `ah implement`, `ah plan`, and `ah research`. The direct agent launchers
  (`ah agent start`, `ah <agent>`) keep the `native` default unless `--task-executor` is given.
- **`--auto-answer` default is engine-derived**, applied after the engine is resolved: engines
  `agent-harbor` / `manager-harness` default to `all`; `native` defaults to `none`. So `ah task`
  (and `implement` / `plan` / `research`) default to `--auto-answer all`, while the direct
  launchers default to `none`. `--auto-answer` participates in the standard precedence chain
  (flag > `AH_AUTO_ANSWER` env > `[manager] auto-answer` config); it has no clap `default_value`.
  See [Configuration.md](Configuration.md#manager-section) and
  [Agent-Question-Automation.md](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob).
- Alias: `--crate-metadata-commits` is accepted as a synonym for `--create-metadata-commits` for convenience.
- Workspace selection flows through `prepare_workspace_with_fallback`, persisting the chosen provider and working-copy mode alongside session metadata. Cloud agents and any browser-automation flags (including `--browser-profile`, `--workspace`, and `--codex-workspace`) are disabled for this release and will return a clear error.
- Delivery: `--delivery pr` requires `--target-branch` and an explicit push to a configured remote (non-interactive requires `--push-to-remote true`). `--delivery patch` never pushes; branch delivery prompts unless push intent is provided. This flag's vocabulary is `pr|branch|patch` and nothing else: it decides how a **finished** task's result is handed back. The refinement campaigns spell their own `--delivery` `commit|no-commit|branch|pr`, because a per-round checkpoint inside a running campaign is a different decision — see [`ah spec`](#ah-spec-specification-lifecycle). Same flag name, disjoint value sets, on purpose.
- Notifications default to `yes` and propagate to spawned task managers. `--follow` triggers a monitoring hand-off (TUI/WebUI per `ui` config) focused on the newly created session.

##### Multiple Agent Support

The `--agent` flag can be supplied more than once to launch multiple agents working in parallel in isolated FS branches (see [FS-Snapshots-Overview](../Public/FS Snapshots/FS-Snapshots-Overview.md)). Each `--agent` parameter specifies a different agent type that will run concurrently on the same task.

**Usage Patterns:**

- `--agent claude --agent codex`: Launches both Claude and Codex agents in parallel
- `--agent openhands --instances 3`: Launches 3 instances of OpenHands agent
- `--agent claude --model sonnet --instances 2 --agent codex`: Launches 2 Claude instances with the latest version of the Sonnet model and 1 Codex instance with its default model

**Instance Parameter Behavior:**

- `--instances` and `--model` apply to the last `--agent` parameter specified
- If `--instances` or `--model` is supplied before any `--agent` parameter, they apply to the first agent
- When `--instances` or `--model` is specified without `--agent`, they apply to the default agent
- Each agent type gets its own isolated filesystem branch for parallel execution

This enables sophisticated workflows where different AI agents can collaborate on the same task, each bringing their unique strengths to different aspects of the work.

##### Cloud Agent Support

See [Cloud-Automation.status.md](Cloud-Automation.status.md) for the dedicated implementation roadmap covering browser automation workers, secure tunnels, and provider-specific adapters.

The following cloud agent types are supported: `cloud-codex`, `cloud-copilot`, `cloud-cursor`, and `cloud-jules`. These agents run on external cloud platforms, typically configured and operated through a web interface.

**Cloud Agent Types:**

- `cloud-codex`: OpenAI Codex running on ChatGPT platform
- `cloud-copilot`: GitHub Copilot with cloud execution
- `cloud-cursor`: Anthropic Claude via Cursor IDE cloud
- `cloud-jules`: Google Jules

**Workspace Configuration:**

- `--workspace <NAME>`: Specifies the cloud workspace where the agent will work (generic option)
- Provider-specific options with higher precedence:
  - `--codex-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-codex
  - `--copilot-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-copilot
  - `--cursor-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-cursor
  - `--jules-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-jules

**Launch Methods:**

- **API-based**: When the cloud service provides programmatic job launching APIs
- **CLI-based**: When the cloud service offers command-line tools for job submission
- **Browser Automation**: Currently required for all cloud agents due to lack of support for the above

**Browser Automation Integration:**
All cloud agents currently require browser automation for:

- Authentication and session management
- Workspace selection and navigation
- Job submission and monitoring
- Result retrieval and download

**Configuration Storage:**
While these options can be supplied on the command line, typical usage involves setting them in local project configuration:

```bash
# Set cloud workspace for current project
ah config codex-workspace "workspace-name-used-at-codex"
ah config workspace "workspace-name-used-everywhere-else"
```

Behavior overview:

- Local vs Remote: With a configured/provided `remote-server`, AH calls the server's REST API to create/manage the task. Otherwise, AH runs locally.
- Third‑party clouds: Some agents can run on external clouds (e.g., Google Jules, OpenAI Cloud Codex). In such cases, flags like `--instances`, `--browser-*`, or `--codex-workspace` apply only when supported by the selected agent/platform. AH surfaces capabilities via discovery and validates flags accordingly.
- Sandbox/runtime: Local runs honor `--sandbox`: `devcontainer` (when available), `local` (default, process sandbox/profile using namespaces/seccomp on Linux or Seatbelt profiles on macOS), or `disabled` (policy‑gated, direct host process execution). See [Sandbox-Profiles](Sandbox-Profiles.md) and [FS-Snapshots-Overview](../Public/FS Snapshots/FS-Snapshots-Overview.md).
- Target branch: `--target-branch` specifies the branch where agent results should be delivered/pushed (used with `--delivery branch` or `--delivery pr` modes).

##### Preserved `agent-task` Behaviors

The `ah task` command preserves and extends the core functionality of the existing `agent-task` command. The preserved behavior is implemented in the following Ruby modules:

- **CLI Implementation**: [`legacy/ruby/lib/agent_task/cli.rb`](../../legacy/ruby/lib/agent_task/cli.rb) - Core CLI functionality and command processing
- **VCS Operations**: [`legacy/ruby/lib/vcs_repo.rb`](../../legacy/ruby/lib/vcs_repo.rb) - Repository detection, branch management, and VCS integration
- **Task Management**: [`legacy/ruby/lib/agent_task.rb`](../../legacy/ruby/lib/agent_task.rb) - Main module coordinating task operations

**Branch and Task Management:**

- **Branch Creation**: When `--branch <NAME>` is provided, creates a new VCS branch for the task (supports Git, Mercurial, Bazaar, Fossil)
- **Branch Validation**: Validates branch names using VCS-specific rules
- **Task Recording**: Records initial tasks and follow-up tasks in structured task files under `.agents/tasks/`
- **Task File Format**: Uses timestamped files in `YYYY/MM/DD-HHMM-branch-name` format
- **Follow-up Tasks**: Supports appending additional tasks to existing branches

**Editor and Input Handling:**

- **Editor Discovery**: Uses `$EDITOR` environment variable with intelligent fallback chain (nano, pico, micro, vim, helix, vi)
- **Prompt Sources**: Supports `--prompt` for direct text, `--prompt-file` for file input, or interactive editor session
- **Editor Hints**: Provides helpful template text when launching editor for task input. The hint generator follows these steps, similar to how [`git commit` templates](https://git-scm.com/docs/git-commit#Documentation/git-commit.txt---templatelttemplategt) use comment-prefixed guidance:
  1. Resolve the user’s preferred comment prefix. By default we use `#` followed by a space. When `task-editor.use-vcs-comment-string` (config option, default `true`) is enabled and we are inside a Git repository, pull the value from `git config core.commentString` so the hint matches local tooling.

  2. If the configuration option `task-template` is not specified, insert a blank line (no prefix) where the user will type the prompt.
     If the option is specified, treat it as a file path. The configuration system ensures that relative file path are resolved in relation to the file where they appear (or the working dir when supplied from the command-line).

  3. Render a block with: a reminder that comment lines are ignored, and mentioning how the task creation operation can be aborted (by entering a blank description). End with an explanation that saving the file and exiting the editor will result in the agent work being delivered according the configured delivery method (the explanation should point out the concrete method by inserting a different string depending on the active configuration options).

  4. When the user saves, strip every line that starts with the resolved comment prefix and trim trailing whitespace; collapse multiple blank lines into a single newline before validation.

  5. If the resulting content is empty, abort with “Task prompt aborted (no content after removing comments).”

- **Empty Task Validation**: Prevents creation of empty tasks with clear error messages

**VCS Integration:**

- **Repository Detection**: Auto-discovers VCS repository root by walking parent directories
- **Multi-VCS Support**: Full support for Git, Mercurial, Bazaar, and Fossil repositories
- **Commit Message Format**: Uses standardized "Start-Agent-Branch: branch-name" format with metadata
- **Remote URL Detection**: Automatically detects and records target remote URLs for push operations
- **Branch Cleanup**: Properly cleans up failed branch creation attempts

**Push and Remote Operations:**

- **Interactive Push**: Prompts user for remote push confirmation (unless `--push-to-remote` is specified)
- **Non-Interactive Mode**: `--push-to-remote <BOOL>` flag for automated workflows

**Development Environment:**

- **DevShell Recording**: `--devshell <NAME>` records development shell names from flake.nix
- **Flake Integration**: Parses Nix flake files to discover available development shells
- **DevShell Validation**: Validates devshell names against flake.nix configuration

**Error Handling and UX:**

- **Descriptive Errors**: Provides clear, actionable error messages for all failure scenarios
- **Repository Validation**: Validates repository state and VCS type detection
- **Branch Name Validation**: Enforces VCS-specific branch naming rules
- **Cleanup on Failure**: Ensures proper cleanup of partial operations
- **Interactive abort affordance (TUI)**: During interactive prompts (for example, “Prompt user to select repo/workspace and target branch”), the TUI footer shows a dynamic list of context-sensitive shortcuts. When a prompt is active, it MUST include “Esc Back” and “Ctrl+C Abort” to indicate safe navigation and abort; on the dashboard (no modal/prompt), it MUST include “Ctrl+C Ctrl+C Quit”. Shortcuts are displayed only when actionable.

Flow (high‑level):

```mermaid
flowchart TD
  %% High-level Task Creation Flow with explicit assignments and subgraphs
  start_ah_task["Start: ah task invoked"] --> are_we_inside_repo{Inside VCS repository?}

  are_we_inside_repo -->|Yes| are_task_files_enabled{create-task-files enabled?}
  are_we_inside_repo -->|No| are_repo_or_workspace_provided{--repo or --workspace provided?}

  are_repo_or_workspace_provided -->|Yes| resolve_target["Resolve repository/workspace target"]
  are_repo_or_workspace_provided -->|No| are_we_in_non_interactive_mode{--non-interactive?}
  are_we_in_non_interactive_mode -->|Yes| exit_interactive_required["Exit (code 10): interactive selection required"]
  are_we_in_non_interactive_mode -->|No| prompt_select_target["Prompt user to select repo/workspace and target branch\n(footer: Esc Back, Ctrl+C Abort)"]

  resolve_target --> is_target_local_repository{Target is local repository?}
  prompt_select_target --> is_target_local_repository
  is_target_local_repository -->|Yes| chdir_to_repo["Change directory to selected repo"]
  is_target_local_repository -->|No| skip_local_branch_and_task_files["Skip local branch and task file creation (remote repo)"]

  chdir_to_repo --> are_task_files_enabled

  are_task_files_enabled -->|Yes| create_local_branch["Create local task branch (validate or feature-branch from current)"]
  are_task_files_enabled -->|No| skip_local_branch_and_task_files

  create_local_branch --> collect_task_input["Collect task input (prompt, prompt-file, or editor)"]
  skip_local_branch_and_task_files --> collect_task_input

  collect_task_input --> is_task_content_empty{Task content empty?}
  is_task_content_empty -->|Yes| exit_abort["Abort: no task created"]
  is_task_content_empty -->|No| record_or_commit["If task files enabled: record task file;\nelse if create-metadata-commits: create metadata-only commit"]

  record_or_commit --> should_push_now{"Push to remote now? (--yes/--push-to-remote)"}
  should_push_now -->|Yes| push_branch["Push branch"]
  should_push_now -->|No| skip_push["Skip push"]

  push_branch --> proceed_to_execution["Proceed to execution"]
  skip_push --> proceed_to_execution

  %% Fleet orchestration entry: a fleet can mix local and remote members
  proceed_to_execution --> is_fleet_configured{fleet specified?}
  is_fleet_configured -->|Yes| expand_fleet["Expand fleet (resolve members and roles)"]
  is_fleet_configured -->|No| single_member["Single-member session"]

  %% Handle single-member path using the same subgraphs
  single_member --> is_remote_server_configured{remote-server configured?}
  expand_fleet --> fanout_local_remote["For each member: route by location"]
  fanout_local_remote --> is_member_remote{member is remote?}
  is_member_remote -->|Yes| plan_server_side_task["Plan server-side task; send to server; receive task ID"]
  is_member_remote -->|No| select_working_copy
  single_member --> is_remote_server_configured
  is_remote_server_configured -->|Yes| plan_server_side_task
  is_remote_server_configured -->|No| select_working_copy

  %% Local execution subgraph with explicit assignments
  subgraph Local_Execution_Path [Local Execution Path]
    select_working_copy["working_copy := resolve(config/flags)"] --> select_fs_provider["fs_snapshots := resolve(config/flags)"]
    select_fs_provider --> record_selection["Record selection in local DB"]
    record_selection --> wc_in_place{working_copy == in-place?}

    %% In-place: snapshots may still be enabled
    wc_in_place -->|Yes| in_place_snapshots_disabled{fs_snapshots == disable?}
    in_place_snapshots_disabled -->|Yes| run_in_place_no_snaps["Run in-place; snapshots disabled"]
    in_place_snapshots_disabled -->|No| run_in_place_with_snaps["Run in-place; capture snapshots per provider (Git/ZFS/Btrfs/AgentHarborFS)"]

    %% Not in-place: workspace preparation may depend on snapshots
    wc_in_place -->|No| not_in_place_snaps_disabled{fs_snapshots == disable?}
    not_in_place_snaps_disabled -->|Yes| prepare_wc_only["Prepare workspace (working_copy only); persist workspace_path + cleanup_token"]
    not_in_place_snaps_disabled -->|No| prepare_fs_workspace["Prepare workspace (provider + working_copy); persist workspace_path + cleanup_token"]
  end

  plan_server_side_task --> is_follow_flag_set{--follow flag?}
  is_follow_flag_set -->|Yes| launch_ui_focus_remote_task["Launch UI; focus on new remote task"]
  is_follow_flag_set -->|No| return_task_id_exit["Return task ID and exit"]

  run_in_place_no_snaps --> which_runtime{runtime}
  run_in_place_with_snaps --> which_runtime
  prepare_fs_workspace --> which_runtime
  prepare_wc_only --> which_runtime
  which_runtime -->|devcontainer| runtime_devcontainer["Run in devcontainer"]
  which_runtime -->|local| runtime_local["Run with sandbox profile"]
  which_runtime -->|disabled| runtime_nosandbox["Run without sandbox"]

  runtime_devcontainer --> are_notifications_enabled
  runtime_local --> are_notifications_enabled
  runtime_nosandbox --> are_notifications_enabled

  are_notifications_enabled{notifications enabled?} -->|Yes| configure_notification_parameters["Configure notification parameters for subprocesses"]
  are_notifications_enabled -->|No| skip_notification_parameters["Skip notification parameters"]

  configure_notification_parameters --> launch_record_follow["Launch ah agent record/follow as applicable"]
  skip_notification_parameters --> launch_record_follow

  launch_record_follow --> monitor_until_completion["Monitor execution until completion"]
  monitor_until_completion --> emit_notification_if_enabled["Emit OS notification if enabled"]
  emit_notification_if_enabled --> done["Done"]

  exit_abort --> done
  exit_interactive_required --> done
  return_task_id_exit --> done
```

Behavior:

**Remote vs Local Execution:**

- With a configured/provided `remote-server`, the CLI calls the server’s REST API to create the task. The server creates (or schedules) the task, performs branch creation server‑side when required, and returns a `taskId` immediately. The `taskId` MUST be usable for both polling and SSE streaming. If `--follow` is set, the CLI SHALL attach live monitoring to this `taskId` (WebUI or TUI is selected depending on the `ui` config value).
- For local execution, the CLI MUST detect the repository root and VCS type (Git, Mercurial, Bazaar, Fossil) by walking parent directories from the current working directory.

**Branch and Task Management:**

- Branch name validation: `NAME` MUST match the regex `^[A-Za-z0-9._-]+$` (common subset across supported VCS). Invalid names SHALL cause a validation error and abort.
- Primary branches: If not creating a new branch (no `--branch` given), the CLI MUST refuse to run on primary branches named `main`, `master`, `trunk`, or `default`.
- Feature branching: If currently on an agent task branch and `--branch <NAME>` is provided, the CLI MUST create a new branch from the current HEAD (feature‑branching from an agent branch).
- Follow‑up tasks: If currently on an agent task branch and `--branch` is NOT provided, the CLI MUST append a follow‑up task to the existing task file.
- Task file path (when task files are enabled): `.agents/tasks/YYYY/MM/DD-HHMM-<branch>` (UTC time, zero‑padded month/day/hour/minute). The file MUST be created if this is the initial task for the branch; follow‑ups MUST append to the same file separated by the delimiter line `--- FOLLOW UP TASK ---`.
- Initial commit message (first task commit on a branch) MUST include the following lines:
  - `Start-Agent-Branch: <branch>`
  - `Target-Remote: <url>` (only when a default remote URL is discoverable)
  - `Dev-Shell: <name>` (only when `--devshell` is provided)

- `--create-task-files <yes|no>`: When `no`, the CLI MUST skip local branch and task file creation entirely and proceed with cloud/remote automation paths (server‑side branch creation). When `yes` (default), the CLI MUST perform local branch and task file creation as specified.
- `--create-metadata-commits <yes|no>`: Controls whether to create metadata-only commits when task files are disabled. Defaults to `yes`. When `--create-task-files yes`, this option is implied `yes` and cannot be turned off for the initial task commit (the commit carries task metadata alongside the task file changes). When `--create-task-files no` and `--create-metadata-commits no`, the CLI MUST avoid creating any local commits prior to execution.

**Input Handling:**

- `--prompt <TEXT>`: The CLI MUST use `<TEXT>` verbatim as the task content.
- `--prompt-file <FILE>`: The CLI MUST read the entire file contents as task content. If the file cannot be read, the command MUST abort with an error that includes the underlying reason.
- Interactive editor (no input flags):
  - Editor resolution order MUST be: `$EDITOR` env var if set; otherwise the first available in PATH among: `nano`, `pico`, `micro`, `vim`, `helix`, `vi`. If none are present, default to `nano`.
  - The CLI MUST create a temporary file containing a single leading blank line followed by the exact template below, then launch the editor on that file:

```
# Please write your task prompt above.
# Enter an empty prompt to abort the task creation process.
# Feel free to leave this comment in the file. It will be ignored.
```

- Upon editor exit, the CLI MUST strip both the template block and any single leading blank line from the file, normalize `CRLF` to `LF`, and use the remaining content as the task.
- Empty content: If, after processing, the task content is empty or consists only of whitespace, the CLI MUST abort gracefully with a clear message (no error), making no changes.

**Development Environment Integration:**

- `--devshell <NAME>`: When provided, the CLI MUST validate that `flake.nix` exists at the repository root and that `<NAME>` is an existing `devShell` for the current system. On failure, it MUST abort with an error. When successful, the `Dev-Shell: <name>` line MUST be included in the initial commit message for the task.
- devShell discovery: The CLI SHOULD resolve the current system and list devShells under `devShells.<system>`; if unavailable, it MAY fall back to enumerating any system’s devShells.

**Push and Remote Operations:**

- Automatic push: If `--push-to-remote true` is provided, or `--yes` is set, the CLI MUST push the newly created branch to the default remote without prompting.
- Interactive prompt: If neither `--push-to-remote` nor `--yes` is set, the CLI MUST prompt exactly:

```
Push to default remote? [Y/n]:
```

- An empty response MUST be treated as `Y`.
- Any response whose first character (case‑insensitive) is `y` MUST be treated as Yes; otherwise No.
- Non‑interactive push behavior: When `--non-interactive` is set and neither `--push-to-remote` nor `--yes` is given, the CLI MUST abort with a non‑interactive error (exit code 10) indicating that `--push-to-remote` is required.

**Error Handling and Cleanup:**

- The flow charts in this document must be implemented precisely. All checks and error handling must be implemented.
- Repository detection failures MUST abort with a descriptive error including the path from which discovery began.
- Branch name validation MUST use the regex above; violations SHALL abort with a descriptive error.
- Primary branch protection MUST be enforced as specified.
- On errors after creating a new branch locally but before successful completion, the CLI MUST switch back to the original branch and delete the newly created branch (Git: `git branch -D <name>`, Fossil: close branch).
- All fatal errors MUST be emitted on stderr with actionable messages.

**Runtime and Execution:**

- Runtimes: `devcontainer`, `local` (sandbox profile using namespaces/seccomp on Linux or Seatbelt profiles on macOS), `disabled` (policy‑gated).
- Multi‑OS fleets: Snapshots are taken on the leader only; followers receive synchronized state. See [Multi-OS-Testing](Multi-OS-Testing.md).
- Fleet resolution and orchestration: When `--fleet` is provided (or a default fleet is defined in config), the `ah task` invocation produces an explicit fleet plan that assigns each member to a controller (`client` or `server`). No reachability probing is used to decide this. The client then orchestrates both local and remote execution accordingly:
  - Local members (controller: client): The client creates one or more local executions, potentially combining a local sandbox and local VMs, applying the selected sandbox profile to each member.
  - Remote members (controller: server): The client issues the appropriate remote‑server requests per member (respecting per‑member server selection) and monitors returned `taskId`s.
  - Membership info for remote executors is discovered via the server’s existing endpoints (e.g., `GET /api/v1/executors`) and selected by the user/config.
  - Coordination: The client emits/consumes events required by the multi‑OS flow (leader FsSnapshot, sync‑fence, run‑everywhere), as specified in [Multi-OS-Testing](Multi-OS-Testing.md).
- State: The CLI MUST persist session/task state in the local SQLite database.
- Outside a repo (remote/cloud targeting): Branch creation and task recording MUST occur server/cloud‑side; the CLI MUST return/display the `taskId`.

**Advanced Features:**

- Fleet resolution: When `--fleet` is provided (or a default fleet is defined in config), AH expands the fleet into one or more members. For local members, it applies the referenced sandbox profile; for `remote` members, it targets the specified server URL/name. See also the orchestration details above.
- Browser automation: When `--browser-automation true` (default), launches site-specific browser automation (e.g., Codex) using the selected agent browser profile. When `false`, web automation is skipped
- Browser automation modes: with local branch/task file creation (default) or server/cloud-only mode when `--create-task-files no`
- Codex integration: If `--browser-profile` is not specified, discovers or creates a ChatGPT profile per [Codex browser automation](Browser-Automation/Codex.md), optionally filtered by `--chatgpt-username`. Workspace is taken from `--codex-workspace` or config; branch is taken from `--branch`.
- Branch autocompletion: Uses standard git protocol for suggestions:
  - Local mode: `git for-each-ref` on the repo; cached with debounce
  - REST mode: server uses `git ls-remote`/refs against admin-configured URL to populate its cache; CLI/Web query capability endpoints for suggestions

**Non‑Interactive Mode:**

- When `--non-interactive` is set:
  - Any operation that would require interactive selection (e.g., selecting repo/workspace/branch while outside a repo without `--repo`/`--workspace`) MUST abort with exit code 10.
  - Any interactive confirmation (e.g., push prompt) MUST abort with exit code 10 unless the corresponding flag (`--push-to-remote` or `--yes`) is provided.
  - Editor launch is disallowed; the user MUST provide `--prompt` or `--prompt-file`. Otherwise, exit code 10.

##### Exit Codes

The `ah task` command returns the following exit codes:

| Exit Code | Description              | Example Causes                                  |
| --------- | ------------------------ | ----------------------------------------------- |
| 0         | Success                  | Agent launched successfully, task recorded      |
| 1         | General error            | Invalid arguments, repository not found         |
| 2         | Repository error         | VCS operation failed, branch creation failed    |
| 3         | Agent launch error       | Agent binary not found, runtime unavailable     |
| 4         | Authentication error     | Cloud agent auth failed, API key invalid        |
| 5         | Network error            | Remote server unreachable, connection timeout   |
| 6         | Resource error           | Insufficient disk space, memory limits exceeded |
| 7         | Validation error         | Invalid branch name, unsupported agent type     |
| 8         | Configuration error      | Missing required config, invalid workspace      |
| 9         | Browser automation error | Browser unavailable, automation script failure  |
| 10        | Interactive required     | `--non-interactive` used but user input needed  |

##### Notifications System

The `--notifications` option (default: "yes") controls whether OS-level notifications are emitted when tasks complete.
The behavior is defined in the [Handling-AH-URL-Scheme](Handling-AH-URL-Scheme.md) document.

##### Agent Execution Architecture

When agents are spawned, the execution follows this detailed process:

###### Local Agent Execution

1. **SQLite Recording**: Agent spawn details are immediately recorded in the local SQLite database with session metadata
2. **Thin Wrapper Process**: Local agents are executed via `ah agent record` command that:
   - Wraps the agent process with session recording
   - Uses ah-agent-record to capture terminal output and timing
   - Monitors process lifecycle and detects completion
   - Records all console interactions and outputs
3. **Completion Detection**: The wrapper detects when agent work is complete through:
   - Process exit codes
   - Agent-specific completion signals
4. **Result Storage**: All outputs, logs, and artifacts are stored in the SQLite database

###### Cloud Agent Execution

See the implementation roadmap in [Cloud-Automation.status.md](Cloud-Automation.status.md) for detailed milestones covering browser automation workers, access-point tunnels, and CLI integration.

1. **Browser Automation Launch**: Cloud agents are launched using browser automation that:
   - Handles authentication and session management
   - Navigates to the appropriate cloud platform
   - Submits the task with proper parameters
   - Monitors execution progress in real-time
2. **Dual Monitoring**: Cloud agents support both:
   - **Browser Stream Monitoring**: `ah agent follow-cloud-task` translates live browser output to terminal display
   - **TUI Integration**: Launch `ah tui` interface to monitor cloud agent progress alongside local activities
3. **Unified Recording**: Cloud monitoring processes are recorded using the same `ah agent record` mechanism as local agents

###### Notification and Result Delivery

When tasks complete:

1. **Wrapper Notification**: The thin wrapper process emits OS notifications with:
   - Task completion status
   - Custom `agent-harbor://` links to results
   - Platform-specific notification actions

2. **WebUI Integration**: Clicking notification links:
   - Checks if AH WebUI server is running
   - Auto-launches WebUI server if needed
   - Opens the specific task results page
   - Displays all recorded session data from SQLite

3. **Cross-Platform Support**: The notification system works across all supported platforms with appropriate fallbacks for systems without native notification support.

### 3) Sessions

#### ah session list

```text
ah session list [OPTIONS]

DESCRIPTION
  List sessions, optionally filtered by status, workspace, or repository.

OPTIONS
  --status <...>              Filter by session status
  --page <N>                  Select a 1-based result page (default: 1)
  --per-page <N>              Sessions per page (default: 50)
  --all                       Request the full unbounded session list
  --workspace <...>           Filter by workspace
  --repo <...>                Filter by repository
  --remote-server <NAME|URL>  Target remote server
```

When `--remote-server` and REST target configuration are omitted, REST-backed
`ah session` commands discover the local daemon from the active daemon PID file
and use its advertised REST endpoint. If the PID file/socket is missing or
stale, they start the per-user daemon with the same auto-daemonization path used
by task-starting commands and then retry discovery.

SESSION IDENTIFIERS:

- REST-backed session commands require an explicit `SESSION_ID`; use
  `ah session list --status running` to discover recent running sessions.
- `ah session list` is bounded to 50 recent sessions by default so large
  recording stores remain inspectable from the CLI and WebUI automation. Use
  `--page`/`--per-page` for paging or `--all` for diagnostics that require the
  complete REST response.
- In single-user local daemon mode, `ah session list` also includes
  foreground launcher sessions that have durable daemon event recordings.
- Primary form: `<branch_name>` (branch name on the target repo).
- If the same branch exists in multiple repos, we use `<repo>/<branch_name>` as the session ID where `<repo>` is the VCS root directory name.
- If still ambiguous (multiple sessions with same `<repo>/<branch_name>`), numeric suffix: `<repo>/<branch_name>.<N>` (N starts at 1).
- `ah session list` includes repo name and creation time; output is sorted by creation time (most recent first).

#### ah session attach

```text
ah session attach <SESSION_ID> [--read-only] [--server <NAME|URL>]
                               [--backlog <screen|N|none>]

DESCRIPTION
  Attach your terminal to a running session's live terminal, wherever that
  session is running. Works like `tmux attach`: you see the real terminal
  output, your keystrokes go to the session, and detaching leaves it running.

  Locality is not something you have to know or state. `ah session attach`
  resolves <SESSION_ID> in this order and uses whichever matches first:

    1. A session on this machine        → attaches directly over the recorder's
                                          local session socket (no network).
    2. A session on any machine in your → the server you are signed in to
       fleet                              mediates: it opens a terminal stream
                                          over that executor's enrollment
                                          channel and pipes it to you.
    3. A share permalink / token         → `ah session join` semantics.

  Case 2 requires a server (`ah login`, or `--remote-server`); the machine
  running the session does NOT need a public address, an SSH daemon, or an open
  inbound port. Its executor already holds an outbound connection to the
  server, and the terminal stream rides that.

BEHAVIOR
  - On attach the current screen is repainted from the session's scrollback
    before live output resumes, so you never land on a blank terminal.
    `--backlog` selects how much: `screen` (default), a byte count, or `none`.
  - Detaching (Ctrl-b d by default, or just closing the terminal) does not stop
    the agent, does not end the session, and does not lose output — the session
    keeps recording. Reattaching later replays and resumes.
  - Several people may attach at once. Output fans out to everyone; keystrokes
    from every read-write attachment interleave into the one terminal, exactly
    as a shared tmux window behaves.
  - The terminal is sized to the smallest attached client so nobody sees a
    truncated screen; detaching may grow it back.
  - `--read-only` attaches without the ability to send input. Read-only is
    enforced on the machine running the session, not merely in your client.
  - A dropped network connection detaches; it never kills the session.

AUTHORIZATION
  Read-write attachment requires the `executor.attach_terminal` permission,
  which is deliberately distinct from `executor.read_logs` — reading a
  recording is observation, typing into a live agent is control. See
  Executor-Enrollment.md §3.4.1.

SEE ALSO
  `ah session join` — the same runtime reached through a share permalink or
  capability token, for people outside your organization.
```

#### ah session run

```text
ah session run <SESSION_ID> <PROCESS> [ARGS...]

DESCRIPTION
  Launch a process (e.g., VS Code, debugger) inside the session namespace to
  inspect the filesystem and running processes safely.

ARGS
  PROCESS   Process to launch (e.g., vscode, debugger)
  ARGS      Arguments to pass to the process
```

#### ah session logs

```text
ah session logs <SESSION_ID> [OPTIONS]

DESCRIPTION
  Stream or tail session logs.

OPTIONS
  -f, --follow   Follow log output
  --tail <N>     Show last N lines
```

#### ah session pause

```text
ah session pause <SESSION_ID>

DESCRIPTION
  Pause a running session.
```

#### ah session resume

```text
ah session resume <SESSION_ID> [PROMPT]

DESCRIPTION
  Resume a paused session; if PROMPT is omitted, uses "Please continue".
```

#### ah session cancel

```text
ah session cancel <SESSION_ID>

DESCRIPTION
  Cancel a running session.
```

#### ah session files

```text
ah session files <SESSION_ID> [OPTIONS]

DESCRIPTION
  List files for the session workspace (subject to server capabilities).

OPTIONS
  --status <added|modified|deleted|renamed>  Filter by file status
  --path <PATTERN>                           Filter by file path (supports wildcards)
  --json                                     Output in JSON format

ARGUMENTS
  SESSION_ID                                 Session identifier
```

BEHAVIOR:

- Lists all files that were modified during the agent session
- Shows file status, lines added/removed, and modification timestamps
- Supports filtering and JSON output for scripting

#### ah session diff

```text
ah session diff <SESSION_ID> [FILE_PATH] [OPTIONS]

DESCRIPTION
  Show file diffs for the specified session or individual file.

OPTIONS
  --context <N>                   Number of context lines (default: 3, max: 10)
  --full                          Include full file content instead of just diff
  --format <unified|split|html>   Diff format (default: unified)
  --files <FILE1,FILE2,...>       Specific files to include (default: all modified files)
  --json                          Output in JSON format

ARGUMENTS
  SESSION_ID                      Session identifier
  FILE_PATH                       Optional specific file path
```

BEHAVIOR:

- Shows unified diff format by default with configurable context lines
- Supports showing diffs for all modified files or specific files
- Can display full file content when --full is specified
- Supports HTML format for web integration

#### ah session snapshots

```text
ah session snapshots <SESSION_ID> [OPTIONS]

DESCRIPTION
  List all filesystem snapshots for the session.

OPTIONS
  --format <table|json>   Output format (default: table)
  --json                  Output in JSON format
```

BEHAVIOR:

- Lists all available filesystem snapshots for the session
- Shows snapshot metadata including size, creation time, and usability for branching
- Provides detailed information for snapshot management and cleanup

#### ah session-file

```text
ah session-file list <PATH> [--agent <claude-code|codex|goose|opencode|grok>] [--json]
ah session-file inspect <PATH> [--agent <claude-code|codex|goose|opencode|grok>] [--events] [--json]
ah session-file convert <INPUT> --to <claude-code|codex|goose|opencode|grok> --output <PATH> [--from <AGENT>] [--up-to-event-index <N>] [--message <TEXT>] [--target-version <VER>] [--overwrite] [--json]
ah session-file inspect-ahr <AHR_FILE> [--events] [--limit <N>] [--json]
```

DESCRIPTION
Inspect and convert local third-party agent session files by file or
directory path. `list` recursively discovers supported native session files
while skipping common build/cache directories. `inspect` parses one native
session file through the same watcher infrastructure used by live sessions.
`convert` parses native input into `ObservedEventTimeline` and emits the
target format through the existing per-agent `AgentSessionWriter`
implementations. `inspect-ahr` decodes an Agent Harbor `.ahr` recording by
path and replaces the debugging-only `just inspect-ahr` helper for normal CLI
use.

SUPPORTED NATIVE FORMATS
`claude-code`, `codex`, `goose`, `opencode`, and `grok`. When `--agent`/`--from` is
omitted, the CLI infers the format from known session-file path patterns such
as `.claude/projects/.../*.jsonl`,
`.codex/sessions/.../*.rollout.jsonl`,
`.local/share/goose/sessions/*.jsonl`, supported OpenCode storage paths, and
`.grok/sessions/<encoded-cwd>/<session-uuid>/chat_history.jsonl`.
For copied files outside those directories, pass `--agent` or `--from`.

Defaults: REST-backed `logs`, `pause`, `resume`, `cancel`, `files`, `diff`,
and `snapshots` require an explicit `<SESSION_ID>`. Discover recent sessions
with `ah session list --status running`. `attach` resolves a session locally
first and falls through to the fleet when a server is configured (see
[`ah session attach`](#ah-session-attach)); `run` remains a local-namespace
operation unless implemented by a specific launcher.

Behavior:

- Local daemon mode reads session records and durable event recordings from the
  daemon state; `logs --tail <N>` returns reconstructed session log events.

Remote sessions:

- When a session runs on another machine (VM or remote host), `ah session attach` does **not** shell out to SSH. The server mediates: it opens a terminal stream over the target executor's existing enrollment channel (`AttachSessionTerminal`, [Executor-Enrollment.md §6.3](Executor-Enrollment.md#63-service-definition-pattern)) and pipes it to the client over `WS /api/v1/sessions/{id}/terminal`. The remote host needs no public address, no inbound port, and no reachable `sshd` — it already dials out to the server. This is the same stream the WebUI's terminal panel consumes, so CLI and browser attachment cannot diverge.
- SSH remains available for _shell_ access to an executor host (as opposed to attaching to a session's terminal) via HTTP CONNECT through the access point, with optional client‑side relay in hybrid fleets. See [Multi‑OS Testing](Multi-OS-Testing.md) and [Can SSH work over HTTPS?](../Research/Can-SSH-work-over-HTTPS.md).

### 5) Repositories and Projects

#### ah repo list

```text
ah repo list [OPTIONS]

DESCRIPTION
  List repositories from the local catalog. Shows repository name, path, current branch,
  state (dirty/clean), and VCS type in a formatted table.

OPTIONS
  --local               Only show repositories discovered via local filesystem scanning
  --provider <NAME>     Filter by provider name (e.g., 'local')
  --search <QUERY>      Filter by repository name or path (case-insensitive substring match)
  --sort <FIELD>        Sort by: name, path, or last-accessed (default: name)
  --compact             Compact output format (no borders, minimal columns)
  --json                Output as JSON for automation

EXAMPLES
  ah repo list
  ah repo list --search harbor --sort last-accessed
  ah repo list --json | jq '.repositories[].name'
```

The list shows repositories with visual indicators:

- `✔` (clean) - Repository has no uncommitted changes (green)
- `` (dirty) - Repository has uncommitted changes (yellow, Nerd Font sync icon)
- `!` (inaccessible) - Repository cannot be accessed (red)
- `?` (unknown) - Repository state cannot be determined (dim)

#### ah repo scan

```text
ah repo scan --path <PATH> [OPTIONS]

DESCRIPTION
  Scan a directory tree to discover all VCS repositories and add them to the catalog.
  Discovers Git, Mercurial, Bazaar, and Fossil repositories automatically.

OPTIONS
  --path <PATH>         Directory path to scan (required)
  --refresh             Re-scan even if repositories are already in catalog
  --max-depth <N>       Maximum directory depth to scan (default: no limit)
  --exclude <PATTERN>   Glob pattern to exclude (can be specified multiple times)
  --json                Output as JSON for automation

EXAMPLES
  ah repo scan --path ~/code
  ah repo scan --path ~/projects --max-depth 3
  ah repo scan --path ~/work --exclude '**/archive/*' --refresh
```

Default exclusions: `node_modules`, `.git`, `target`, `build`, `dist`, `vendor`, `.cache`

#### ah repo show

```text
ah repo show <PATH> [OPTIONS]

DESCRIPTION
  Display detailed information about a specific repository.

OPTIONS
  --branches            Include list of all branches
  --json                Output as JSON for automation

ARGUMENTS
  PATH                  Repository path (absolute or relative)

EXAMPLES
  ah repo show .
  ah repo show ~/code/myproject --branches
  ah repo show /home/user/repo --json
```

Shows: ID, path, VCS type, state, remote URL, current branch, and optionally all branches.

#### ah repo add

```text
ah repo add <PATH> [OPTIONS]

DESCRIPTION
  Manually add a repository to the catalog. Validates that the path contains a valid
  VCS repository before adding.

OPTIONS
  --json                Output as JSON for automation

ARGUMENTS
  PATH                  Repository path (absolute or relative)

EXAMPLES
  ah repo add ~/code/newproject
  ah repo add /path/to/repo
```

Generates a unique ID from the repository's path hash and adds metadata to the catalog.

#### ah repo remove

```text
ah repo remove [PATH] [OPTIONS]

DESCRIPTION
  Remove one or all repositories from the catalog. Requires confirmation unless --yes is specified.

OPTIONS
  --all                 Remove all repositories from the catalog
  --yes                 Skip confirmation prompt
  --json                Output as JSON for automation

ARGUMENTS
  PATH                  Repository path (absolute or relative, not required if --all is used)

EXAMPLES
  ah repo remove ~/code/oldproject
  ah repo remove /path/to/repo --yes
  ah repo remove --all
  ah repo remove --all --yes
```

Only removes the catalog entry; does not delete the repository from disk.

#### ah repo branch

The `ah repo branch` command group provides comprehensive branch management capabilities for repositories in the catalog. All subcommands support the `-C/--directory` option to specify a repository by path, name, or ID from the catalog.

##### ah repo branch list

```text
ah repo branch list [OPTIONS]

DESCRIPTION
  List branches in a repository with filtering and sorting options. Shows branch name,
  state (active/merged/stale), ahead/behind counts, and last commit timestamp.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  -a, --all                       Show all branches (local and remote)
  -r, --remote                    Show only remote-tracking branches
  --merged                        Show only branches merged into the default branch
  --stale [DAYS]                  Show only stale branches (default: 30 days)
  --sort <FIELD>                  Sort by: name, date, or state (default: name)
  --compact                       Compact output format (no borders, minimal columns)
  --json                          Output as JSON for automation

EXAMPLES
  ah repo branch list
  ah repo branch list --all
  ah repo branch list --merged --sort date
  ah repo branch list --stale 14
  ah repo branch list -C myproject --json
```

Branch state icons in the output:

- `*` Current branch (green)
- `○` Active/default branch (green)
- `✓` Merged branch (cyan)
- `!` Stale branch (yellow)
- `[protected]` Protected branch indicator

##### ah repo branch show

```text
ah repo branch show [BRANCH] [OPTIONS]

DESCRIPTION
  Display detailed information about a specific branch including tip commit,
  ahead/behind counts, upstream tracking, and branch state.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  --json                          Output as JSON for automation

ARGUMENTS
  BRANCH                          Branch name (default: current branch)

EXAMPLES
  ah repo branch show
  ah repo branch show main
  ah repo branch show feature/auth --json
```

##### ah repo branch create

```text
ah repo branch create <NAME> [OPTIONS]

DESCRIPTION
  Create a new branch. Validates the branch name against VCS rules and checks
  for protected branch patterns.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  --from <REF>                    Base branch or commit to create from (default: current branch)
  -c, --checkout                  Checkout the new branch after creation
  --json                          Output as JSON for automation

ARGUMENTS
  NAME                            Name of the new branch

EXAMPLES
  ah repo branch create feature/new-ui
  ah repo branch create hotfix/bug-123 --from main --checkout
  ah repo branch create experiment --from v1.2.0
```

##### ah repo branch delete

```text
ah repo branch delete <BRANCH>... [OPTIONS]

DESCRIPTION
  Delete one or more branches. Prompts for confirmation unless --yes is specified.
  Protected branches require --force to delete.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  -f, --force                     Force deletion even if the branch has unmerged changes
  --remote                        Also delete the remote branch (requires push access)
  -y, --yes                       Skip confirmation prompt
  --json                          Output as JSON for automation

ARGUMENTS
  BRANCH                          Branch name(s) to delete (can specify multiple)

EXAMPLES
  ah repo branch delete old-feature
  ah repo branch delete feature/done bugfix/fixed --yes
  ah repo branch delete main --force  # Delete protected branch
```

#### ah workspace list

```text
ah workspace list

DESCRIPTION
  List workspaces. Local mode lists local workspace groups; remote mode lists server-defined workspaces. When `--agent codex-cloud` is specified, the list returns workspaces from the Codex Cloud service.
```

#### ah workspace create

```text
ah workspace create [OPTIONS] <DIR_OR_URL>...

DESCRIPTION
  Create a workspace and populate it with repository paths or URLs.

OPTIONS
  --name <NAME>         Workspace name (required in local mode)
  --description <TEXT>  Optional description

ARGUMENTS
  DIR_OR_URL            One or more repository directories or git URLs
```

Behavior:

- Local mode: creates/updates a named workspace in local state with the provided repositories; directories are validated; git URLs are recorded for future cloning.
- Server mode: proxies to REST to create a workspace; repository URLs must be reachable by the server.

### 5a) Repo Init & Instructions

#### ah repo init

```text
ah repo init [OPTIONS] [PROJECT-DESCRIPTION]

DESCRIPTION
  Initialize a repository with dev environment scaffolding and agent instructions (agent-driven).

OPTIONS
  --path <PATH>                           Repository path (default: current directory)
  --vcs <git|hg|bzr|fossil>                Version control system (default: git)
  --devenv <nix|nix-shell|devbox|devenv|spack|mise|flox|guix|conda|bazel|buck2|pants|please|brioche|custom|none>
                                           Specifies how the development environment will be managed (default: nix)
  --deps <NAME>                            Dependency manager/ecosystem hint
  --direnv <yes|no|auto>                   Enable direnv (default: auto)
  --devcontainer <yes|no|auto>             Enable devcontainer (default: auto)
  --task-runner <just|make|...>            Task runner tool (default: just)
  --branch <NAME>                          Branch name for the delegated task (default: repo-init)
  --agent <TYPE>                           Agent launcher to use for the delegated task
  --dry-run                                Print the composed task prompt without launching the task

ARGUMENTS
  PROJECT-DESCRIPTION                      Description of the project
```

Behavior and defaults:

- Defaults: `--vcs git`, `--task-runner just`, `--devenv nix`, `--devcontainer auto`, `--direnv auto`, `--branch repo-init`.
- Agent-driven initialization: `ah repo init` composes a prompt from `ah-lib/workflows/repo-init.md` and delegates execution to `ah task create` in non-interactive assume-yes mode. The selected flags become prompt fragments, and `--dry-run` prints the composed prompt without launching an agent.
- ah-lib overrides: the repo-init workflow prompt is a normal ah-lib runtime asset. `--ah-lib` replaces the built-in library, and `--ah-lib-overlay` can override just `workflows/repo-init.md` while falling back to the built-in assets.
- The composed prompt instructs the agent to:
  - Propose testing frameworks and linters appropriate for the project; ask the user for approval.
  - Upon approval, generate an [AGENTS.md](../AGENTS.md) documenting how to run tests and lints using the selected task runner.
- Post-initialization linking: After [AGENTS.md](../AGENTS.md) exists, the agent should create symlinks for supported agents so their instruction files resolve to [AGENTS.md](../AGENTS.md) (same behavior intended for `ah repo instructions link --supported-agents=<...>`). Relative symlinks; add to VCS.
- Dev environment scaffolding: Based on flags, scaffold devcontainer, direnv, and the development environment (e.g., Nix flake) using the agent flow. `--devenv no|none` skips dev env scaffolding.
- VCS: Initializes the selected VCS if the directory is not yet a repository; for existing repos, proceeds without reinitializing.
- When `nix` and `just` are enabled, uses the `set shell := ["./scripts/nix-env.sh", "-c"]` trick that is used by the agent-harbor repository.
- The `dynamic-instructions(\.md|\.txt)?` file is processed like a task description file and it may include [workflow commands](./Workflows.md). The result of processing the file is written to AGENTS.md and then symlinks are created in the usual way for all supported agent types. This is typically done in the nix flake devShell shellHook or the .envrc file. It uses the shebang `#!/usr/bin/env ah agent instructions` which makes it easy to implement minor edit modes in editors such as vim and emacs. When dynamic instructions are used, the created instruction file links are added to the VCS ignore files.

The whole repo initialization is performed as an agentic task. The `ah repo` tool combines automated steps with prompt engineering to adapt to the specifics of the user project.

#### Repo init templates — Provisional

Template loading and arbitrary template-declared flag expansion are not implemented in the current CLI. The accepted behavior today is ah-lib workflow prompt composition as described above. The following template model is retained as provisional design material:

1. The provided template may include a slot for the project description. When a slot description is not provided, the project description follows the text in the template.
2. The provided template declares variables that the user can provide as command-line flags. The flags listed above are merely the variables of the default template.
3. The CLI parser should allow arbitrary name/value pairs to supplied to this command. Supplying a parameter that's not declared in the template is an error. If a parameter doesn't have a default value specified in the template, not supplying it on the command-line is considered an error.
4. The syntax of the GitHub slug is `org/repo:file`. `org:file` is also a valid syntax. The repo then is assumed to be named `repository-templates`. Supplying just `org` is also a valid syntax. The template is then assumed to be `repository-templates:default`.
5. The template is passed as an initial prompt to the agent. Typically, it will instruct the agent to ask clarifying questions before initializing the repository.
6. Once the repository is initialized, `ah repo instructions link` is automatically executed to create agent instruction symlinks.

Editor behavior:

- Editor resolution follows the standard order defined by configuration (CLI flag, env, config, PATH discovery) and supports non-interactive failure with a clear error and `--prompt-file` alternative where applicable.

Output and exit codes:

- Human-readable status by default; `--json` emits a structured result with keys: `repoRoot`, `vcs`, `devenv`, `devcontainer`, `direnv`, `taskRunner`, `supportedAgents`, `agentsMdCreated`, `symlinksCreated`, `agentSessionId` (if applicable).
- Exit codes: 0 on success; non-zero for validation errors, editor launch failure, agent launch failure, VCS errors, or filesystem permission issues.

Examples:

```bash
ah repo init --task-runner just --deps nix --devcontainer yes --direnv yes "CLI tool for repo automation"
ah repo init --vcs hg --devenv none --devcontainer no --direnv no  # no dev env scaffolding
ah repo init --dry-run --agent codex "Rust CLI for repository automation"
```

#### ah repo instructions create — Provisional

```text
ah repo instructions create [OPTIONS]

DESCRIPTION
  Generate or update agent instruction files for an existing repository.

OPTIONS
  --dynamic-agent-instructions <yes|no>    Creates agent instructions files from a single file stored
                                           in `.agents/dynamic-instructions.md` (default: yes)
  --supported-agents <all|codex|claude|grok|cursor|windsurf|zed|copilot|...>
                                           Supported agent types (default: all)
```

Behavior:

- Similar to `repo init`, but intended for existing repositories. The agent is explicitly instructed to review the repo before collecting additional details from the user and to propose testing frameworks and linters if missing or misconfigured. Upon approval, writes or updates `dynamic-instructions.md` or [AGENTS.md](../AGENTS.md) with task‑runner specific instructions and then creates agent instruction symlinks for the specified supported agents.
- Status: documented design, not implemented in the current CLI. Today `ah repo init` delegates to `ah task` with the `repo-init.md` ah-lib workflow.

Output and exit codes:

- Mirrors `repo init` keys where applicable; adds `reviewFindings` list in `--json` mode.

#### ah repo instructions link — Provisional

```text
ah repo instructions link [OPTIONS] [SOURCE-FILE]

DESCRIPTION
  Create relative symlinks from per‑agent instruction paths to a single source file.

OPTIONS
  --supported-agents <all|codex|claude|grok|cursor|windsurf|zed|copilot|...>
                                           Supported agent types (default: all)
  --force                                  Force overwrite existing symlinks
  --dry-run                                Show what would be done without making changes

ARGUMENTS
  SOURCE-FILE                              Source instruction file (default: AGENTS.md)
```

````

Behavior:

- Creates relative symlinks from various agent instruction locations to a single source file (default: [AGENTS.md](../AGENTS.md)). Supports selecting which agent toolchains to target via `--supported-agents` (default: `all`).
- If `source-file` is not provided, and exactly one known instruction file exists in the repo, use it as the source; otherwise require `source-file` or emit a clear error.
- On conflicts:
  - Existing identical symlink → no‑op.
  - Existing different symlink or regular file → require `--force` or skip with a warning.
- Always create parent directories as needed. After creating symlinks, add them to VCS (`git add -f` or tool‑equivalent) when the repo is cleanly detected.

JSON output and exit codes:

- `--json` emits `{ repoRoot, source, agents:[], created: N, skipped: N, gitAdded: N }`. Non‑zero exit when preconditions fail (no repo, missing source, unknown agents).

Notes:

- In `repo init` and `repo instructions create`, this symlink step is executed automatically after [AGENTS.md](../AGENTS.md) exists.
- Status: documented design, not implemented in the current CLI.

#### ah repo check (SC11)

```text
ah repo check [OPTIONS] [PATH]

DESCRIPTION
  Run the project's `.devcontainer/ah-healthcheck` script and report
  its outcome. Per [Devcontainer-User-Setup.md §"Health Check
  Entrypoint (Contract)"](Nix-Devcontainer/Devcontainer-User-Setup.md):
  if a project ships a `.devcontainer/ah-healthcheck`, this command
  prefers running it via `devcontainer exec --workspace-folder <repo>`
  when the Dev Containers CLI is on PATH; otherwise it invokes the
  script directly on the host. When no healthcheck script is present,
  the command falls back to `just health` / `make health` in the repo
  root.

ARGUMENTS
  PATH                    Repository path (default: current directory).

OPTIONS
  --host                  Skip the `devcontainer exec` path and run
                          the healthcheck directly on the host. Useful
                          when iterating on the script itself without
                          rebuilding the container.
  --json                  Forward `--json` to the underlying
                          healthcheck script and echo its structured
                          output verbatim.

BEHAVIOR
  Resolution strategy (in order):
    1. Look for `<repo>/.devcontainer/ah-healthcheck`.
    2. If present AND `--host` was passed (or the `devcontainer` CLI
       is not on PATH), run it directly.
    3. If present AND `devcontainer exec` is available, invoke
       `devcontainer exec --workspace-folder <repo> --
       .devcontainer/ah-healthcheck [--json]`.
    4. If absent, try `just health` / `make health` in the repo root.
    5. If none of the above are available, exit with an error.

  Stdout from the healthcheck is echoed verbatim so JSON consumers
  can parse the structured output. The function returns the script's
  exit code (Ok for 0, error for non-zero).

See also:
  - [Nix-Devcontainer/Devcontainer-User-Setup.md](Nix-Devcontainer/Devcontainer-User-Setup.md) — the healthcheck contract.
  - [Nix-Devcontainer/Devcontainer-Design.md](Nix-Devcontainer/Devcontainer-Design.md) — devcontainer image layering and design.
```

````

#### ah health

```text
ah health [OPTIONS]

DESCRIPTION
  Perform diagnostic health checks for configured agent tools, filesystem snapshot providers, and runtime environment.

OPTIONS
  --self-test                  Run quick installation self-test (verify binaries, Node.js, FUSE, sandbox)
  --supported-agents <all|codex|claude|grok|cursor|windsurf|zed|copilot|...>
                               Supported agent types (default: all)
  --check-agent-credentials <skip|check|debug>
                               Agent credential checking level: skip (don't check), check (standard, default), debug (shows secrets)
  --path <PATH>                Path to analyze for filesystem snapshot provider status (default: current working directory)
  --skip-fs                    Skip filesystem snapshot provider detection
  --starting-points            Run starting point health diagnostics
```

Behavior:

- **Installation Self-Test** (`--self-test`): Runs quick verification that all installed components work correctly. This is ideal for verifying package installation. Tests include:
  - Binary execution tests (ah, ah-fs-snapshots-daemon, agentharborfs-fuse, codex, codex-acp, claude-code-acp)
  - Node.js availability check for claude-code-acp
  - FUSE availability check (fusermount3)
  - Sandbox smoke test (verifies namespace creation and libseccomp work)
  - Snapshot daemon connectivity check (if daemon is running)

  The self-test completes in under 2 seconds and exits with non-zero code if any critical test fails. Skipped tests (e.g., binaries not in PATH, daemon not running) do not cause failure.

- Performs diagnostic health checks for the presence and login/auth status of configured agentic tools (e.g., Codex, Claude, Grok, Cursor, Windsurf, Copilot, OpenHands). For each tool, detect CLI/SDK presence and attempt a lightweight auth status probe (non‑destructive). Honors `supported-agents` from config/flags; default is `all`.

- **Agent Credential Checking**: Controlled by `--check-agent-credentials`:
  - `skip`: Skip credential checking entirely and don't exit on authentication failures
  - `check` (default): Check credentials and show basic authentication status, exit on failures
  - `debug`: Check credentials, show full credential information including secrets, and don't exit on authentication failures (WARNING: exposes sensitive information)

- **FS Snapshot Provider Status**: Runs filesystem snapshot provider detection for the specified path (or current working directory) using the standard [FS Snapshot Provider Selection](CLI-FS-Snapshot-Provider-Selection.md) algorithm. Reports the selected provider, capabilities, and mount point information. This is the same detection logic used by `ah agent fs status`, integrated into the unified health check output. Use `--skip-fs` to omit this section.

- **Starting Points Health** (`--starting-points`): Collects diagnostics for the session starting-point cache. Reports:
  - Number of active and tombstoned (backing snapshot missing) starting points.
  - Total disk usage of active entries.
  - Count of stale entries (older than 30 days) and corrupted entries (invalid metadata).
  - Per-repository breakdown of entry count and disk usage.
  - Actionable remediation suggestions (e.g. `ah gc starting-points` to clean up).
  - Overall status: `healthy` (no issues), `warning` (tombstoned, stale, or corrupted entries found), or `unhealthy` (cache inaccessible).

  When combined with `--json`, the starting-points section is emitted as a separate JSON object with fields: `status`, `active_count`, `tombstoned_count`, `total_disk_usage_bytes`, `stale_count`, `corrupted_count`, `per_repo`, `warnings`, and `suggestions`.

Output and exit codes:

- Human‑readable table by default; `--json` emits `{ agent: { present, version, authenticated, details }, fs_snapshot: { provider, path, mount_point, capabilities, provider_data } }` per tool. Non‑zero exit if any requested agent tool is present but unauthenticated, unless `--check-agent-credentials=skip` or `--check-agent-credentials=debug` is specified.

- When `--check-agent-credentials=debug` is used, JSON output includes an additional `token` field containing the actual credential value for authenticated agents.

- The command also prints the detected shell, terminal environment, and the availability of supported terminal multiplexers.

#### ah extras

```text
ah extras [--json] <SUBCOMMAND>

DESCRIPTION
  Manage Extras — one unified add-on unit bundling agent-affecting pieces (skill
  files + MCP servers + plugins + the credentials they require) AND workspace UI
  surfaces (`[[ui_plugins]]`), translated to each agent's native format at launch
  and synced to the executor the agent runs on. Enablement and per-extra options
  are ordinary configuration — the `extras.<name>.enabled` and
  `extras.<name>.options.<key>` keys of the `extras` config fragment, sourced
  across the database scopes (tenant / team / workspace / repo) and the
  config-file layers and merged by the general configuration engine. Because the
  keys are per-extra, the effective default set is the union of the scopes'
  enabled Extras by construction; per-task overrides use `--with`/`--without` on
  the agent-launch commands (`ah <agent>`, `ah agent start`). Extra grants are
  security-critical and enforced by the fragment's `enforced` **pins**
  (`ah config <key> --explain` shows the owning `extras` fragment + any pin). See
  Extras.md.

SUBCOMMANDS
  list                          List available and default-enabled Extras (by
                                scope), each with its enablement `state`. A
                                `disabled` Extra (its offered catalog entry was
                                removed) is shown with its `disabled_reason` and
                                remediation text, never silently dropped.
  info <NAME>                   Show an Extra's manifest: title, readme, skills,
                                MCP servers, plugins, UI plugins, required
                                credentials, the `[[options]]` schema, declared
                                capabilities, `affects_sessions`, and — when the
                                Extra is disabled — its remediation (the
                                `remediation-file` markdown when set, else the
                                inline `remediation` string).
  add <NAME> [--from <PATH>]    Enable an Extra by setting
                                `extras.<NAME>.enabled = true` in the `extras`
                                fragment at the chosen scope (`--scope
                                <tenant|team|workspace|repo>`, default `tenant`).
                                `--from <PATH>` adds from a local file/directory
                                (the primitive the Marketplace install reduces
                                to). Repo-scope enablement propagates to every
                                workspace that includes the repo.
  remove <NAME>                 Disable an Extra by clearing/setting
                                `extras.<NAME>.enabled` in the `extras` fragment
                                at the chosen scope (`--scope
                                <tenant|team|workspace|repo>`, default `tenant`).
  options <NAME> --set KEY=VALUE [--scope <tenant|team|workspace|repo>]
                                Write the `extras.<NAME>.options.<KEY>` keys into
                                the `extras` fragment at a scope (via the config
                                system / fragment projection). Keys and value
                                types are validated against the manifest's
                                `[[options]]` schema; a `secret-ref` option
                                resolves to a vault credential, never a plaintext
                                value. Repeatable `--set`. Default scope
                                `tenant`.
  install <NAME>[@<VERSION>]    Fetch a signed Extra from the Marketplace, verify
                                it, and add it (reduces to add-from-file).
                                Until the Marketplace lands (EX6), pass
                                `--from <PATH>` to install from a local source
                                over the same add-from-file path.
  publish <PATH>                Publish an Extra to the Marketplace
                                (requires the `publication.approve` grant).

EXAMPLES
  ah extras add figma-wireframing
  ah extras add repo-stats --scope workspace
  ah extras add my-extra --from ./extras/my-extra
  ah extras options repo-stats --set project=storefront --set window=90d --scope repo
  ah extras info figma-wireframing
  ah extras list --json
```

The offered Marketplace catalog is refreshed as **one subsystem** of the general
server-configuration reload (`ah config reload`, in the [`ah config`](#ah-config)
section), not through a marketplace-specific command.

#### ah credentials

```text
ah credentials [--json] [--compact] <SUBCOMMAND>

DESCRIPTION
  Manage credential accounts (registry, acquisition, encryption). Honors layered config; stores under `credentials.storage-path` (or resolved platform config dir/AH_HOME).

GLOBAL OPTIONS
 --json                         Emit machine-readable JSON for any subcommand output.
 --compact                      Use dense human output (affects list/encrypt-status).
```

##### ah credentials add

```text
ah credentials add <codex|claude|cursor|gemini|grok> [NAME] [--encrypted] [--passphrase <P>]
ah credentials import <codex|claude|cursor|gemini|grok> [NAME] [--encrypted] [--passphrase <P>]

DESCRIPTION
  Launch agent-specific acquisition in an isolated temp HOME, extract credentials, write registry entry, and mark status active/expired based on extraction metadata.

OPTIONS
  --encrypted                   Store the new account encrypted at rest.
  --passphrase <P>              Passphrase to use when `--encrypted` is set (prompts if omitted).

EXAMPLES
  ah credentials add codex "work-codex"
  XAI_API_KEY=xai-... ah credentials add grok "metered-xai"
  ah credentials add cursor --encrypted --passphrase "s3cr3t"
  ah credentials import claude work-claude
  ah credentials import grok work-grok
```

##### ah credentials list

```text
ah credentials list [--json] [--compact]

DESCRIPTION
  Display accounts grouped by agent with status indicators; JSON includes `name`, `agent`, `aliases`, `encrypted`, `status`, `created`, `last_used`.
```

##### ah credentials remove

```text
ah credentials remove <ACCOUNT> [--json]

DESCRIPTION
  Remove an account and delete both plaintext and encrypted credential files. Errors on unknown accounts.
```

##### ah credentials verify

```text
ah credentials verify <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--json]

DESCRIPTION
  Decrypts if needed and validates the stored credential payload. On success updates `last_used` and sets status to `active`.
```

##### ah credentials reauth

```text
ah credentials reauth <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--json]
ah credentials refresh <ACCOUNT> [--mode <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--passphrase <P>] [--vault-passphrase <P>] [--remote --executor <ID>] [--executor-url <URL>]

DESCRIPTION
  Re-run acquisition for an existing account, replacing stored credentials and refreshing `last_used`/status. `--method native` runs the agent's normal login flow; `--method web` routes browser-based subscription login through an Agent Harbor browser profile.

OPTIONS
  --passphrase <P>              Passphrase for encrypted accounts.
  --method <native|web>         Re-authentication workflow (default: native).
  --browser-profile <PROFILE>   Agent Browser Profile for `--method web` (default: default).
  --timeout-seconds <SECONDS>   Login timeout in seconds (default: 1800).

EXAMPLES
  ah credentials reauth codex-work --method web --browser-profile work-chatgpt
  ah credentials reauth gemini-personal --method web --timeout-seconds 2400
  ah credentials refresh codex-work --mode web --browser-profile work-chatgpt
```

##### ah credentials encrypt

```text
ah credentials encrypt <ACCOUNT> [--passphrase <P>] [--json]

DESCRIPTION
  Convert a plaintext account to AES-256-GCM using Argon2id-derived key (tunables from `credentials.crypto`). Removes the plaintext file after writing encrypted payload.
```

##### ah credentials decrypt

```text
ah credentials decrypt <ACCOUNT> [--passphrase <P>] [--json]

DESCRIPTION
  Decrypt an encrypted account back to plaintext and remove the encrypted file.
```

##### ah credentials encrypt-status

```text
ah credentials encrypt-status [ACCOUNT] [--json] [--compact]

DESCRIPTION
  Report encryption state (`encrypted`/`plaintext`) for all accounts or a specific one.
```

##### ah credentials device

```text
ah credentials device list
ah credentials device rename <DEVICE_ID> <NAME>
ah credentials device revoke <DEVICE_ID> [--passphrase <P>]

DESCRIPTION
  Manage enrolled vault devices. `revoke` removes the device's wrapped UMK and rotates the UMK, requiring a passphrase.
```

##### ah credentials unlock-method

```text
ah credentials unlock-method show
ah credentials unlock-method set <auto|password|os-keychain|tpm|passkey> [--passphrase <P>]
ah credentials unlock-method rotate <os-keychain|tpm|passkey> [--passphrase <P>]

DESCRIPTION
  Inspect or change the vault unlock methods. Multiple backends may be co-enrolled so any one can unlock the UMK.
```

##### ah credentials unlock/lock

```text
ah credentials unlock [--method <auto|password|os-keychain|tpm|passkey>] [--passphrase <P>] [--remember <DURATION>]
ah credentials lock

DESCRIPTION
  Unlock or lock the local vault session.
```

##### ah credentials recovery

```text
ah credentials recovery export [--passphrase <P>]
ah credentials recovery rotate [--passphrase <P>]
ah credentials recovery shard --threshold <K> --of <N> --custodian <LABEL=HEX_PUBLIC_KEY>... [--recovery-key <KEY>]
ah credentials recovery org-escrow-enable --org-id <ID> --org-public <HEX_PUBLIC_KEY> [--passphrase <P>]
ah credentials recovery org-escrow-disable
ah credentials recovery status

DESCRIPTION
  Manage zero-knowledge recovery paths: Emergency Kit export/rotation, Shamir shards, and opt-in organizational escrow.
```

##### ah credentials share/sync

```text
ah credentials share <ACCOUNT> --team <TEAM> [--refresher <MEMBER>] [--server <SERVER>] [--passphrase <P>]
ah credentials unshare <ACCOUNT> --team <TEAM>
ah credentials sync [--push | --pull | --status] [--dry-run] [--server <SERVER>] [--passphrase <P>]

DESCRIPTION
  Share credentials with teams under authorized-refresher provenance and synchronize vault objects with the platform.
```

NOTES

- Passphrases may be supplied via `--passphrase` or will be prompted from stdin.
- Storage precedence: `credentials.storage-path` > `AH_HOME/credentials` > platform config dir; owner-only permissions enforced where supported.
- Temp acquisition directories are cleaned automatically; stale temp dirs older than 24h are pruned opportunistically.

#### ah browser-profiles

```text
ah browser-profiles [--json] <SUBCOMMAND>

DESCRIPTION
  Manage agent browser profiles — persistent browser data directories used by
  `ah ask`, `ah research`, and `ah agent ask-expert` for headless browser
  automation with pre-authenticated sessions.

GLOBAL OPTIONS
  --json    Emit machine-readable JSON for any subcommand output.
```

##### ah browser-profiles list

```text
ah browser-profiles list [--json]

DESCRIPTION
  List all agent browser profiles with their active AI service cookies and
  creation date.
```

##### ah browser-profiles show

```text
ah browser-profiles show <NAME> [--json]

DESCRIPTION
  Show detailed info about a profile including per-service cookie verification
  status (ChatGPT, Claude, Gemini, Grok).

ARGUMENTS
  NAME    Profile name (default: "default")
```

##### ah browser-profiles create

```text
ah browser-profiles create <NAME> [--import-from <BROWSER:PROFILE>]

DESCRIPTION
  Create a new empty browser profile with metadata. Optionally import cookies
  from an installed browser in the same step.

ARGUMENTS
  NAME    Profile name (lowercase slug matching [a-z0-9][a-z0-9-_]{0,62})

OPTIONS
  --import-from <BROWSER:PROFILE>   Import cookies from an installed browser
                                    (e.g. "Chrome:Default", "Firefox:default-release")
```

##### ah browser-profiles delete

```text
ah browser-profiles delete <NAME> [--force]

DESCRIPTION
  Delete a browser profile and all its browser data.

ARGUMENTS
  NAME    Profile name

OPTIONS
  --force, -f    Skip confirmation prompt
```

##### ah browser-profiles login

```text
ah browser-profiles login [--profile <NAME>] [--url <URL>] [--services <LIST>]

DESCRIPTION
  Open a visible (non-headless) Chromium browser window using the specified
  agent profile's user data directory. The user logs in to AI services
  interactively; cookies are persisted directly in the profile.

  This is the generic manual login/debugging command. It opens Chromium with
  the selected profile and waits for the browser process to exit, then reports
  which known services have cookies in that profile.

  On Linux, if no usable local display is present, AH first launches a nested
  compositor so the browser can render on a headless host. Unlike
  `ah desktop login-session`, this command does not manage the provider-specific
  Electron-vs-real-browser split, does not auto-exit when login is detected,
  and is not the preferred OAuth-gated acquisition path for the M4 workflow.
  Use `ah desktop login-session` when you need the managed interactive-login
  flow that selects the right browser branch and surfacing mode automatically.

OPTIONS
  --profile <NAME>      Target agent profile (default: "default")
  --url <URL>           Open a specific URL instead of the default start page
  --services <LIST>     Open login pages for specific services (comma-separated:
                        chatgpt, claude, gemini, grok)
```

##### ah browser-profiles import-cookies

```text
ah browser-profiles import-cookies [--profile <NAME>] [--from <BROWSER:PROFILE>]
    [--services <LIST>] [--dry-run]

DESCRIPTION
  Import (or re-sync) AI service cookies from an installed system browser into
  an agent profile. When run without --from, enters interactive mode: discovers
  browsers with AI cookies and prompts for selection.

  This is a legacy/manual utility. It does not use the newer managed
  login-acquisition survey/import pipeline added for Linux M6 and macOS M8.
  In particular, it skips Safari entirely and does not implement the
  fail-closed Full Disk Access handling from the managed macOS workflow.

OPTIONS
  --profile <NAME>              Target agent profile (default: "default")
  --from <BROWSER:PROFILE>     Source browser and profile (e.g. "Chrome:Default")
  --services <LIST>            Only import cookies for specific services
  --dry-run                    Show what would be imported without writing

EXAMPLES
  ah browser-profiles import-cookies
  ah browser-profiles import-cookies --from "Chrome:Default" --profile work
  ah browser-profiles import-cookies --services chatgpt,claude
```

##### ah browser-profiles copy-cookies

```text
ah browser-profiles copy-cookies --from <PROFILE> --to <PROFILE>
    [--services <LIST>] [--dry-run]

DESCRIPTION
  Copy AI service cookies between two agent profiles. Both source and target
  use Chromium storage.

OPTIONS
  --from <PROFILE>     Source agent profile name
  --to <PROFILE>       Target agent profile name
  --services <LIST>    Only copy cookies for specific services
  --dry-run            Show what would be copied without writing
```

##### ah browser-profiles discover

```text
ah browser-profiles discover [--json]

DESCRIPTION
  Discover installed system browsers and show which profiles have AI service
  cookies (ChatGPT, Claude, Gemini, Grok). Useful for debugging before running
  import-cookies.

  This discovery command is also legacy/manual: it reports Chromium-family and
  Firefox profiles only. It does not surface Safari's Full-Disk-Access-gated
  status, and it is not the same browser-survey path used by the managed
  login-acquisition workflow in Linux M6/macOS M8.
```

#### ah login/logout

```text
ah login [--server <NAME|URL>] [--device-name <NAME>] [--unlock <auto|password|os-keychain|tpm|passkey>] [--no-sync] [--browser | --device-code] [--passphrase-file <PATH>] [--json]
ah logout [--server <NAME|URL>] [--forget-device] [--wipe] [--all] [--json]
```

DESCRIPTION

`ah login` is how you connect this machine to a central Agent Harbor control
plane — by default the hosted one at `https://agent-harbor.com`, or any
self-hosted `ah server` via `--server`. It authenticates to the platform,
stores a local platform session, and prepares vault unlock/sync plumbing. It
uses local-browser Authorization-Code + PKCE when available unless
`--device-code` is specified; otherwise it falls back to device flow.

**What logging in gets you.** The session is not only a credential store — it
is what turns a single machine into a fleet:

- **This machine joins your fleet automatically.** There is no enrollment step
  to run and no bootstrap token to paste: the per-user daemon notices the new
  platform session and enrolls the host as an owner-scoped executor for as long
  as it runs (see
  [Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)).
  `ah login` pokes the running daemon so this takes effect immediately, and
  spawns one if none is running.
- **Remote control of the whole fleet from one WebUI.** Every machine you sign
  in from appears in the same dashboard; tasks you start there are placed on
  whichever machine can run them.
- **Attach to any session from any terminal.** `ah session attach` works across
  machines once a server mediates — see
  [`ah session attach`](#ah-session-attach).
- **A fleet-wide tray icon.** The menu-bar indicator switches from "agents on
  this laptop" to "agents I am running anywhere"
  ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_Fleet scope_).
- **Credential sync**, as specified in
  [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md).

`--no-sync` stops after authentication (no vault enrollment). It does **not**
disable fleet enrollment; use `ah enroll pause <name>` for that, or stay signed
out. If the tenant's policy does not grant `executor.self_enroll`, login
succeeds and reports that this machine cannot join the fleet — you can still
reach the fleet's other machines.

Signing in is optional. Every Agent Harbor feature that does not inherently
require a second machine works fully signed out, and onboarding's sign-in step
is skippable.

`ah logout` revokes the local platform session and locks the local vault. It
also tears down the automatic enrollment for that server and wipes its identity
material, so the machine leaves the fleet; operator-installed enrollments
(`ah enroll install`) on the same host are untouched. `--all` attempts
best-effort remote sign-out, `--wipe` deletes local synced ciphertext objects,
and `--forget-device` is currently a scaffold for platform device
de-enrollment.

#### ah desktop

```text
ah desktop <SUBCOMMAND> [OPTIONS]
```

DESCRIPTION

Accepted desktop automation command family for diagnostics, accessibility tree inspection, UI actions, screenshots/recordings, OCR, speech capture, remote-view sessions, agent-owned browser profiles, and MCP server mode.

Implemented subcommands:

- `doctor`, `tree`, `find`, `element`, `text`, `wait`
- `action`, `focus`, `type`, `key`, `click`, `scroll`, `drag`
- `run-script`, `launch`, `list-apps`
- `screenshot`, `record`, `record-start`, `record-stop`
- `remote-view-start`, `remote-view-stop`, `remote-view-status`
- `login-session`
- `ocr`, `sr-start`, `sr-stop`, `sr-get-speech`, `sr-last-utterance`, `sr-navigate`, `sr-speak-element`, `sr-assert-speech`
- `profile-create`, `profile-login`, `mcp-server`, `session`

On Linux, `ah desktop login-session` chooses its surfacing mode at runtime.
When AH is running on the user's own machine with a usable desktop session
(`$WAYLAND_DISPLAY` or `$DISPLAY` present, no REST/remote-command environment
active, and the CLI attached to an interactive TTY), it opens the login
browser as a real top-level window and skips the nested-compositor/wayvnc
remote-view stack. When AH is remote-managed, REST-backed, or otherwise
headless/non-interactive, it uses the existing WebUI `/remote-view` flow
backed by wayvnc + noVNC.

#### ah desktop login-session

```text
ah desktop login-session [--profile <NAME>] [--service <chatgpt|claude|gemini|grok>] [--novnc <HOST:PORT>] [--vnc <HOST:PORT>]
```

DESCRIPTION

Open an interactive login session for an agent-owned browser profile on Linux.
The command reuses the managed Chromium profile under the selected Agent Browser
Profile, waits until login is detected, and then exits. The login window is
surfaced either as a real top-level desktop window or through the WebUI
`/remote-view` flow, depending on where AH is running.

This command remains Linux-only for the interactive-login surface. macOS M8 now
supports browser survey plus best-effort session import through the broader
managed login-acquisition workflow, but the macOS interactive-login surface is
still deferred to M9.

Current browser selection is provider-driven:

- `gemini` launches a real Chromium-family browser with
  `--password-store=basic` so Google-backed login can complete in a non-Electron
  browser while still writing cookies into the managed profile. The current
  Linux M4 browser survey accepts Google Chrome, Chromium, Microsoft Edge, or
  Brave for this path.
- `chatgpt`, `claude`, and `grok` keep using the Electron automation host for
  the interactive login window in the current Linux M4 implementation.

Surface selection is automatic on Linux:

- Local desktop: chosen only when AH is running locally, a display server is
  available (`$WAYLAND_DISPLAY` or `$DISPLAY`), no REST/remote-command
  environment is active, and the CLI is attached to an interactive TTY.
- Remote/headless: if AH is REST-backed or remote-managed, if no display is
  available, or if stdin/stdout is non-interactive, AH keeps using the nested
  compositor + wayvnc + noVNC path, and the user completes login through the
  WebUI `/remote-view` page.

By default the login lifetime is unbounded and ends when authentication is
detected or the user aborts with Ctrl-C. Set `AH_LOGIN_TIMEOUT_SECS` to an
integer in the range `0..=3600` to enforce a timeout; `0` or an unset variable
means no timeout. For remote-view mode, `--novnc` and `--vnc` must bind to
loopback IP literals only; `localhost` is rejected.

This is also the Linux interactive-login surface used by the managed
login-acquisition workflow from `ah ask` / `ah agent ask-expert` whenever a
browser-backed provider needs reauthentication. On macOS today, that broader
workflow can still recover via browser survey + best-effort session import, but
if import fails it cannot yet surface this interactive command path. That macOS
M8 import support currently applies to the managed login-acquisition flow, not
to the older `ah browser-profiles discover` / `import-cookies` helpers.

Prerequisites and operational notes:

- The selected `--profile` must already exist as an Agent Browser Profile.
  Create it first with `ah browser-profiles create <NAME>` when needed.
- For `--service gemini`, AH launches a real Chromium-family browser and
  expects one to be installed on the host. Linux M4 currently surveys for
  Google Chrome, Chromium, Microsoft Edge, or Brave.
- In remote-view mode, `--novnc` and `--vnc` stay loopback-only by design and
  must use loopback IP literals (`127.0.0.1`, `::1`, or `[::1]`); hostname
  aliases such as `localhost` are rejected.
  The WebUI reaches noVNC through AH's same-origin `/novnc/` proxy rather than
  by exposing those listeners directly.
- Common failure cases are: missing profile, missing Chromium-family browser
  for `gemini`, a login window that exits before authentication is detected, or
  a non-loopback `--novnc`/`--vnc` endpoint in remote-view mode.

OPTIONS

- `--profile <NAME>`: Agent-owned browser profile to update. Default: `default`.
- `--service <chatgpt|claude|gemini|grok>`: Service whose login page to open.
  Default: `chatgpt`.
- `--novnc <HOST:PORT>`: noVNC bind address for remote-view mode. Default:
  `127.0.0.1:6080`.
- `--vnc <HOST:PORT>`: VNC bind address for remote-view mode. Default:
  `127.0.0.1:5900`.

ARGUMENTS

None.

Examples

```bash
# Open a local desktop login window for the default profile.
ah desktop login-session --service chatgpt

# Launch the real Chromium login path for Gemini in a named profile.
ah desktop login-session --profile work --service gemini

# Bind a remote-view login session to 15 minutes.
AH_LOGIN_TIMEOUT_SECS=900 ah desktop login-session --service gemini
```

```text
`ah onboard`

## DESCRIPTION
  Launches an interactive onboarding wizard that configures `ah` for first-time use (or reconfiguration). It auto-detects supported tools on the system, walks through mandatory and optional steps, and persists the selected setup to the `ah` config file.

## OPTIONS
  No options.

## ARGUMENTS
  No arguments.

## EXIT STATUS
  0   Onboarding completed successfully
  1   Onboarding failed (missing requirements, user cancelled, or config write error)
```

**Complete Specification:** See [User-Onboarding.md](User-Onboarding.md) §TUI Onboarding.

## Examples

```sh
# First-time setup (interactive wizard)
ah onboard

# Re-run onboarding to change multiplexer/agents (uses current config as defaults)
ah onboard

# After successful onboarding
ah tui
```

```

```

### 6) Runtimes, Agents, Hosts (capabilities)

```

ah remote agents

```

```

ah remote runtimes

```

```

ah remote executors

```

REST-backed: proxies to `/api/v1/agents`, `/api/v1/runtimes` and `/api/v1/executors`

Useful for inspecting the capabilities of the remote server.

### 7) Config (Git-like)

#### ah config

```text
ah config [OPTIONS] [KEY [VALUE]]

DESCRIPTION
  Get, set, or list configuration values (Git-style layered scopes).

ARGUMENTS
  KEY                          Configuration key to get or set (optional)
  VALUE                        Value to set for the key (optional)

OPTIONS
  --user                       Target user-level configuration (default)
  --show-origin                Show where each setting comes from (when listing)
  --delete                     Delete the specified configuration key
```

**Usage Patterns:**

- `ah config` - List all configuration settings
- `ah config <KEY>` - Get the value of a configuration key
- `ah config <KEY> <VALUE>` - Set a configuration key to a value
- `ah config <KEY> --delete` - Delete a configuration key
- `ah config --show-origin [KEY]` - Show value origin information

The positional set/delete forms currently write user scope. `--user` is accepted for explicitness. Other write scopes are available through the provisional compatibility subcommands below.

**Examples:**

#### ah config

```text
ah config

DESCRIPTION
  List all configuration settings.
```

#### ah config <KEY>

```text
ah config <KEY>

DESCRIPTION
  Get the value of a configuration key.
```

#### ah config <KEY> <VALUE>

```text
ah config <KEY> <VALUE>

DESCRIPTION
  Set a configuration key to a value.
```

#### ah config <KEY> --delete

```text
ah config <KEY> --delete

DESCRIPTION
  Delete a configuration key.
```

#### ah config --show-origin

```text
ah config --show-origin

DESCRIPTION
  Show configuration settings with their origin files.
```

#### ah config --user <KEY> <VALUE>

```text
ah config --user <KEY> <VALUE>

DESCRIPTION
  Set a configuration key at user scope.
```

Mirrors [Configuration.md](Configuration.md) including provenance, precedence, and Windows behavior.

#### ah config compatibility subcommands — Provisional

```text
ah config show [KEY] [--show-origin]
ah config get <KEY>
ah config set <KEY> <VALUE> [--scope <user|repo|repo-user|cli-config>]
ah config explain <KEY>
```

DESCRIPTION

These subcommands are implemented compatibility forms around the same configuration loader. They remain provisional while the accepted Git-like positional surface is reviewed. `set --scope cli-config` writes through the file named by the top-level `--config <PATH>`.

#### ah config reload

```text
ah config reload [--subsystem <NAME>...] [--json]

DESCRIPTION
  Admin-gated. Trigger a general, hot server-configuration reload without a
  server restart. By default it reloads every reloadable subsystem; pass one or
  more `--subsystem <NAME>` to scope the reload. The result reports the
  per-subsystem effects. Reduces to `POST /api/v1/config/reload`.

  Reloadable subsystems include `marketplace` (re-scan the signed filesystem
  registry `--marketplace <DIR>` / `AH_EXTRAS_MARKETPLACE` + re-read the
  server's offered set) among others. The `marketplace` subsystem's contribution
  to the result is the offered-catalog `added` / `removed` diff versus the
  previous snapshot; a `removed` in-use Extra transitions its enablement rows to
  `disabled` (with remediation) rather than deleting them, and those transitions
  are reported too.

EXAMPLES
  ah config reload --json
  ah config reload --subsystem marketplace --json
```

### 8) Service and WebUI (local developer convenience)

#### ah webui

```text
ah webui [OPTIONS]

DESCRIPTION
  Launch the local WebUI (starts an access point daemon when no remote server is provided).

OPTIONS
  --bind <ADDRESS>            Bind address (default: 127.0.0.1)
  --port <P>                  Port to serve WebUI on
  --max-concurrent-tasks <N>  Maximum concurrent tasks (default: auto-detect)
```

BEHAVIOR:

- If `--remote-server` is not provided, `ah webui` starts a local server daemon
  in‑process (same code path as `ah server`) and points the WebUI at it.

### 9) Shell Completion

#### ah shell-completion install

```text
ah shell-completion install [--shell <bash|zsh|fish|powershell|elvish>] [--dest <DIR>] [--force]

DESCRIPTION
  Install the completion script for your shell.

OPTIONS
  --shell <SHELL>               Shell type (bash|zsh|fish|powershell|elvish). Defaults to detection from $SHELL
  --dest <DIR>                  Install directory. Defaults to a standard per-shell user location
  --force                       Overwrite existing file if present
```

DEFAULT INSTALL LOCATIONS:
bash: ~/.local/share/bash-completion/completions/ah
zsh: ~/.zsh/completions/\_ah (ensures fpath contains ~/.zsh/completions)
fish: ~/.config/fish/completions/ah.fish
powershell: ah.ps1 in the selected completion directory
elvish: ah.elv in the selected completion directory

NOTES:

- Creates parent directories when needed.
- Refuses to overwrite an existing completion file unless `--force` is supplied.

#### ah shell-completion script

```text
ah shell-completion script [SHELL]

DESCRIPTION
  Print the completion script to stdout.

ARGUMENTS
  SHELL                         Shell type (bash|zsh|fish|powershell|elvish). When omitted, detected from $SHELL
```

USAGE:

```bash
# Bash (per-user)
mkdir -p ~/.local/share/bash-completion/completions && \
 ah shell-completion script bash > ~/.local/share/bash-completion/completions/ah

# Zsh
mkdir -p ~/.zsh/completions && \
 ah shell-completion script zsh > ~/.zsh/completions/_ah && \
 echo 'fpath=(~/.zsh/completions $fpath); autoload -U compinit && compinit' >> ~/.zshrc

# Fish
mkdir -p ~/.config/fish/completions && \
 ah shell-completion script fish > ~/.config/fish/completions/ah.fish

# PowerShell (current session)
ah shell-completion script powershell | Out-String | Invoke-Expression
```

NOTES:

- Scripts are generated from the CLI definition (`clap_complete`).

#### ah shell-completion complete — Provisional

```text
ah shell-completion complete [--shell <SHELL>] [--line <LINE>] [--cursor <N>]

DESCRIPTION
  Validate a dynamic-completion request for the current input line.

OPTIONS
  --shell <SHELL>               Shell type (bash|zsh|fish|powershell|elvish). Defaults to detection
  --line <LINE>                 Full command line buffer. Required in the current implementation
  --cursor <N>                  Cursor position in bytes. Defaults to the end of --line
```

BEHAVIOR:

- Current implementation validates `--cursor <= --line.len()` and exits successfully without emitting suggestions. Generated static shell scripts from `script`/`install` provide the working completion behavior today.
- Future dynamic completion may emit one suggestion per line and use context sources such as repo branches, agents, flags, paths, and workspaces.

NOTES:

- The exact dynamic sources (e.g., listing branches or workspaces) are described in the relevant sections of this spec (see Branch autocompletion under Tasks).

#### ah acp

```text
ah acp [OPTIONS]

DESCRIPTION
  Connect to an ACP access point. For ACP endpoints, acts as a thin byte-forwarding bridge over WS/UDS/stdio. For Harbor REST servers, translates REST/SSE TaskEvents into ACP `session/update` and forwards ACP RPCs upstream.

OPTIONS
  --endpoint <URL|PATH>      Access point WS URL or UDS path (defaults to platform ACP socket path)
  --ws                       Force WebSocket transport (overrides endpoint type)
  --uds                      Force Unix socket transport (overrides endpoint type)
  --remote-server <NAME|URL> Target Harbor REST server for REST→ACP bridging
  --session <SESSION_ID>     Load and attach to an existing ACP session on startup
  --daemonize <auto|never|disabled>
                              Behavior when no access point is running (config key: `acp.daemonize`; default: auto)
  --idle-timeout <DURATION>  Idle shutdown when daemonized (default: 24h; only with daemonize=auto)
```

BEHAVIOR:

- Endpoint resolution order: explicit transport flags → `--endpoint` → config keys (`acp.socket-path` / `acp.ws-url`) → platform default UDS path.
- `daemonize=auto`: if no server is running, start it in the background (prefer installer-provisioned service; otherwise double-fork/LaunchAgent/Scheduled Task/DETACHED_PROCESS), then connect; enforces idle shutdown (default 24h). For a UDS endpoint, `ah acp` first attempts to connect; on failure it spawns `ah server --acp-uds <socket>` and retries, removing stale sockets when necessary.
- `daemonize=never`: run the hybrid access-point bridge inline in the `ah acp` process over stdio; no multi-client reuse—session dies with the process. If no access point is reachable, this spins up the same stdio ACP transport used by the access-point daemon.
- `daemonize=disabled`: refuse to start a daemon; error if none is running.
- REST bridge mode (`--remote-server`): streams REST SSE TaskEvents as ACP `session/update`; ACP RPCs become REST calls.
- Session sharing: ACP permits multiple drivers; `--session` uses standard `session/load` to join an existing session and receives the same `session/update` stream (including echoes of its own actions). All connected clients see the same updates; no Harbor-specific policy or roles are required.
- Motivation: a shared access point allows multiple `ah acp` invocations/clients to observe and drive the same ACP session concurrently while Harbor owns execution, edits, and snapshots.

EXAMPLES (updated):

```bash
# Use local default UDS; auto-start daemon if missing
ah acp

# Connect to remote WS access point
ah acp --endpoint wss://ah.example.com/acp/v1/connect

# Bridge to REST server without daemon auto-start
ah acp --remote-server https://ah.example.com --daemonize=disabled

# Bridge to REST server without daemon auto-start
ah acp --remote-server staging --daemonize=disabled
```

### 9a) AI Ask & Research (`ah bundle`, `ah ask`, `ah research`, `ah spec`, `ah plan`, `ah implement`)

Top-level commands for querying AI services and driving phase-oriented workflows from the CLI. These are user-facing commands (as opposed to `ah agent ask-expert` which is pipeline-oriented). See [Long-Horizon-Task-Execution.md SS Phase-Oriented CLI Commands](Long-Horizon-Task-Execution.md#phase-oriented-cli-commands) for how these commands map to execution phases.

**Uniform command shape.** The phase commands `ah research`, `ah spec`, and `ah plan`
share one shape and one knob vocabulary: **`new`** creates the artifact (a rigid/quick
pass), **`refine`** drives an existing artifact to its convergence gate (a first-class
agentic campaign), and `consolidate` / `status` support them. All expose the same knobs —
`--loop {rigid|smart|agentic|program}`, `--until-converged` (default) / `--rounds N`,
`--auto-answer`, the `--deep-research|--deep-think|--instant` modality, reviewers/facets,
and the standard workspace-isolation flags. The **only** legitimate difference between them
is the artifact and its convergence criterion: features → completeness, spec → soundness,
plan → milestone-graph coherence, and (for `ah implement`) code → milestone completion.
`ah task`/`ah implement` share the same `--loop` spectrum and `--auto-answer` boundary.

#### ah bundle

```text
ah bundle [OPTIONS] <NAME>
ah bundle --list

SYNOPSIS
  ah bundle commercial-model
  ah bundle commercial-model --out-dir .cache/bundles/
  ah bundle webui --stdout | ah ask "Review this"
  ah bundle --list

DESCRIPTION
  Produce a named context bundle: pack the files declared in the
  [bundles.<name>] config (its `primer` then its `include` set) into a single
  review/context artifact. Bundles are the first-class, config-driven successor
  to the ad-hoc `repomix-*` Justfile targets, and are consumed by
  `ah ask --attach-bundle`, `ah research --attach-bundle`, and `ah spec refine`
  (one bundle per subsystem). The packer backend (repomix or equivalent) is an
  implementation detail; the named bundle is the contract.

ARGUMENTS
  NAME                  Bundle name defined under [bundles.<name>] in config

OPTIONS
  --list                List configured bundles (name, include globs, size) and exit
  --out <FILE>          Write the packed bundle to FILE
  --out-dir <DIR>       Write to DIR/<name>.<ext> (default: repo bundle cache dir)
  --stdout              Emit the packed bundle to stdout instead of a file
  --format <FMT>        Output style: markdown (default) | xml (overrides config)
  --max-tokens <N>      Single-submission budget (overrides config); warn + split above

CONFIGURATION
  [bundles.commercial-model]
  include    = ["specs/Public/Billing*.md", "crates/ah-billing/**"]
  primer     = ["specs/Public/Glossary.md", "specs/Public/Architecture-Map.md"]
  max-tokens = 120000
```

```bash
# Pack a named bundle into the cache dir
ah bundle commercial-model

# Attach a bundle to a question (equivalent to piping ah bundle --stdout)
ah ask --attach-bundle commercial-model "Review the seat-charge model for contradictions"

# List available bundles
ah bundle --list
```

#### ah ask

```text
ah ask [OPTIONS] [QUESTION]

SYNOPSIS
  ah ask "What is Rust?"
  ah ask --service claude "Explain monads"
  ah ask --all "Compare Rust and Go"
  ah ask --prompt-file question.md
  cat brief.md | ah ask

DESCRIPTION
  Ask AI a question and get a quick answer. Queries browser-automated chat
  services (ChatGPT, Claude, Gemini, Grok) or local agent CLIs. Supports
  multi-provider fan-out, thinking level control, and JSON output.

  Question input (precedence order, first match wins):
    1. Positional argument: ah ask "What is Rust?"
    2. --prompt-file <FILE>: for longer prepared questions
    3. Stdin (piped): auto-detected when stdin is not a TTY

  Default selection: picks the first service in the configured preference
  list that has an authenticated browser profile.

  `ah ask` can also trigger the managed login-acquisition workflow.
  `--allow-login` permits selecting a browser-backed service even when its
  profile is not already authenticated. On Linux, if a selected browser service
  fails with an authentication error during the query, AH runs one re-auth
  pass: verify current status, survey installed browsers, attempt a best-effort
  session import into the managed profile, and if that fails closed, surface
  interactive login either on the local desktop or through WebUI
  `/remote-view`, then retry the query once. On macOS M8, the same flow now
  covers status, survey, and best-effort import, but interactive login
  surfacing still waits for M9.

ARGUMENTS
  QUESTION              The question to ask (optional if using --prompt-file or stdin)

OPTIONS
  --service <SERVICE>        Use specific service (chatgpt, claude, gemini, grok)
  --all                      Fan out to ALL online chat services with profiles
  --with-agents              Also query local agents with active credentials
  --only-agents              Only query local agents (no browser services)
  --include <SERVICES>       Restrict to named services/agents (comma-separated)
  --exclude <SERVICES>       Skip named services/agents (comma-separated)
  --allow-login              Allow selecting services without authenticated
                             profiles; on Linux this may surface the managed
                             interactive-login flow, and on macOS M8 it enables
                             survey + best-effort import before failing closed
  --model <MODEL>            Request specific model (service-dependent)
  --attach-bundle <NAMES>    Attach one or more named context bundles (see
                             `ah bundle` and Configuration.md `[bundles.*]`) as
                             question context. Comma-separated; repeatable.
  --browser-profile <NAME>   Browser profile for auth
  --timeout <SECONDS>        Per-service timeout (default: 120)
  --stream                   Enable streaming output
  --no-stream                Disable streaming output
  --json                     JSON output mode

  Research mode:
  --deep-research            Deep research mode (formerly `ah research` behavior).
                             Enables deep_research, longer timeout (600s), auto-selects
                             services that support deep research, and supports batch
                             file output. Adds all output flags from the old ah research
                             command: -o, --output-dir, --topic, --filename-template.

  Thinking level flags (mutually exclusive):
  --instant                  Fast response, no extended thinking (default)
  --think                    Enable thinking / reasoning mode
  --xthink                   Extra thinking: higher reasoning budget
  --deep-think               Maximum reasoning depth

CONFIGURATION
  [ask]
  service-preference = ["chatgpt", "claude", "gemini", "grok"]
  agent-preference = ["claude", "codex", "grok", "copilot", "cursor", "gemini", "amp"]
  timeout = 120
  stream = true
  thinking-level = "instant"
  allow-login = false
```

```bash
# Quick question
ah ask "What is Rust?"

# Use Claude with thinking
ah ask --service claude --think "Prove sqrt(2) is irrational"

# Fan out to all services, JSON output
ah ask --all --json "What is the meaning of life?"

# Pipe from file
cat brief.md | ah ask --service chatgpt

# Deep research (replaces old ah research behavior)
ah ask --deep-research "Latest advances in quantum error correction"

# Deep research with batch output
ah ask --deep-research --all --topic "quantum-ec" --output-dir ./research/
```

#### ah research (feature-discovery lifecycle)

`ah research` mirrors `ah spec`: **discovery** is a rigid fan-out, **completeness
refinement** is a first-class agentic campaign. Completeness is the research
analogue of soundness, so refinement follows the same doctrine — see
[Spec-Writing.md §Specification Refinement Methodology](Spec-Writing.md#specification-refinement-methodology)
and [Long-Horizon-Task-Execution.md Phase 3](Long-Horizon-Task-Execution.md#phase-3-coherence--completeness-refinement).
It reuses the `ah implement --loop` runtime, named [bundles](CLI.md#ah-bundle),
and the standard workspace isolation modes (isolation-agnostic — worktree
optional).

```text
ah research new [OPTIONS] <DESCRIPTION>        # rigid — broad multi-facet fan-out
ah research refine [OPTIONS] [<facet-glob>]    # agentic (default) — to the convergence gate
ah research consolidate [OPTIONS] [<glob>]     # smart — dedup/merge/split, resolve contradictions
ah research status                             # render the coverage ledger

SYNOPSIS
  ah research "Build me a clone of product P"        # shortcut for `ah research new`
  ah research refine --facets market,technical,competitive,user
  ah research status

DESCRIPTION
  new          Broad feature discovery (rigid): fan research queries across
               facets and services into a feature catalog of small org-mode
               files (ah-lib/specs/Feature-Catalog.md format) + Feature-Index.org.
               EVERY provider's answer is consolidated into the catalog, not
               just the first: the union of the features found, each carrying
               `:reported_by:`. Cross-provider contradictions and any provider
               that failed are recorded in Feature-Index.org's "Discovery
               Sweep" section, so a three-of-four sweep says which one is
               missing. Defaults to deep-research modality. (Old deep-research
               behavior moved to `ah ask --deep-research`.)
  refine       Drive the catalog to the convergence gate (completeness is the
               research convergence criterion; agentic by default): bundle ->
               >=2 independent isolated facet angles -> completeness critic ->
               apply -> consolidate -> gate. Resumable via a durable coverage
               ledger. Each angle runs in a chosen modality
               (deep-research | deep-think | plain ask).
  consolidate  Dedup/merge/split features and resolve contradictions only.
  status       Render coverage signals from the ledger.

ARGUMENTS
  DESCRIPTION           Project description (new)
  facet-glob            Select facet angles by name (refine/consolidate)

OPTIONS (new)
  --output-dir <DIR>    Feature catalog dir (default: specs/Public/<Project>/features/)
  --service <SERVICE>   Use specific service for research queries
  --all                 Fan out to all online services (default)
  --include <SERVICES>  Restrict to named services (comma-separated)
  --exclude <SERVICES>  Skip named services (comma-separated)
  --deep-research       Deep-research modality (default for new)

OPTIONS (refine / consolidate)
  --facets <SPEC>       Independent angles (market,technical,competitive,user
                        and/or personas). Default >=2 distinct; a single-facet
                        completeness claim is refused (correlated blind spots).
  --with-agents / --only-agents  Add / route to local agents (fed the same
                        prompt, told to use web research) as angles
  --deep-research | --deep-think | --instant  Query modality per angle
                        (default: deep-think — it matches the proven manual review flow, and
                        deep research is much slower). Orthogonal to angle identity.
  --attach-bundle <NAMES>   Attach named context bundles as query context
  --loop <MODE>         agentic (default) | rigid (weaker deterministic fallback)
  --until-converged     Run to the convergence (completeness) gate (default)
  --rounds <N>          Cap the number of rounds instead
  --sandbox / --working-copy  Standard workspace isolation (see `ah implement`)
  --delivery <commit|no-commit|branch|pr>  Per-round checkpoint policy; the
                        campaign vocabulary, identical to `ah spec refine`'s
  --delivery-branch-suffix <SUFFIX>  Disambiguate concurrent branch campaigns

SHARED
  --task-executor <ENGINE>  native | agent-harbor (ah) | manager-harness (mh).
                        Default: agent-harbor (so --auto-answer defaults to `all`).
  --auto-answer <CATEGORIES>  Categories AH may answer automatically.

OUTPUT FILES
  specs/Public/<Project>/features/*.org       Individual feature files
  specs/Public/<Project>/Feature-Index.org    Dependency graph summary +
                                              discovery-sweep record (which
                                              providers answered, which did
                                              not and why, what they disputed)
  .feature-discovery/<project>.milestones.org Durable coverage ledger, milestone-file format (refine)

CONFIGURATION
  [research]
  service-preference = ["chatgpt", "gemini", "claude", "grok"]
  timeout = 600
  output-dir = "specs/Public/"
```

```bash
# Discover features for a project idea (shortcut for `ah research new`)
ah research "Build me a clone of product P with features X, Y, Z"

# Drive the catalog to completeness with independent facet angles
ah research refine --facets market,technical,competitive,user

# Inspect coverage signals
ah research status

# For deep research (old ah research behavior), use:
ah ask --deep-research --all --topic "quantum-ec" --output-dir ./research/
```

#### ah spec (specification lifecycle)

`ah spec` is a lifecycle command: **generation** is a rigid pipeline, **refinement**
is a first-class agentic campaign. See [Spec-Writing.md](Spec-Writing.md#ah-spec--command-architecture)
for the authoritative architecture, methodology, and convergence gate.

```text
ah spec new [OPTIONS] [DESCRIPTION]        # rigid — generate a document suite
ah spec refine [OPTIONS] [<bundle-glob>]   # agentic (default) — review to convergence
ah spec consolidate [OPTIONS] [<bundle-glob>]  # smart — redundancy/contradiction pass
ah spec status [<bundle-glob>]             # render the refinement ledger

SYNOPSIS
  ah spec "Build me a clone of product P"          # shortcut for `ah spec new`
  ah spec new --deep "New billing module"          # deep gen hands off to refine
  ah spec refine commercial-model --reviewers chatgpt,gemini
  ah spec status

DESCRIPTION
  new         Generate a complete specification suite (rigid pipeline). --quick
              (1 iteration, minimal) | --deep (generate, then hand off to refine
              instead of a single coherence pass). Uses an `ah research` feature
              catalog as input if available.
  refine      Run the external-design-review refinement loop to convergence over
              one or more subsystem bundles: bundle -> >=2 independent isolated
              reviewers -> un-primed triage -> design-as-planned apply ->
              consolidate -> gate. Agentic by default, reusing the
              `ah implement --loop agentic` runtime; resumable via a durable
              per-subsystem ledger.
  consolidate Removal/simplification/contradiction-resolution pass only.
  status      Render per-subsystem convergence signals from the ledger.

INTERNAL SUB-TOOLS (hidden from `--help`; not a stable surface)
  The refinement loop body runs in ah-lib and calls back into `ah` for the three
  steps that must have exactly one implementation. They are hidden because they
  are the loop's seam, not an operator's vocabulary, and calling them by hand
  writes campaign state directly:
  bundle       Resolve and write the project's refinement bundles, so a campaign
               started from the CLI and one resumed by a loop refine the same
               units under the same names.
  record-round Append one round to the durable ledger. The ONLY writer of that
               format; it re-derives `:convergence_verdict:` from the gate, so
               what a caller supplies is the round's SIGNALS, never its verdict.
               Each property's meaning is normative in Spec-Writing.md
               "The round record" — notably `:reviewers:`, which is the reviewers
               whose verdicts the round could READ, clean or dirty alike, and
               never the ones that merely agreed. Supplying false signals by hand
               is the same as editing the ledger file by hand, which the format
               has always permitted.
  checkpoint   Commit one round's applied edits per `--delivery`, including the
               `no-commit` sentinel.

ARGUMENTS
  DESCRIPTION                Project description (new; optional if --from-features given)
  bundle-glob                Select subsystem bundles by name (refine/consolidate/status)

OPTIONS (new)
  --from-features <DIR>      Use existing feature catalog as input
  --quick                    Quick mode: 1 iteration, minimal spec (default)
  --deep                     Deep mode: generate then hand off to `ah spec refine`
  --output-dir <DIR>         Output directory (default: specs/Public/<Project>/)

OPTIONS (refine / consolidate)
  --reviewers <SPEC>         Reviewer set: models (chatgpt,gemini) and/or personas
                             (chatgpt:security,chatgpt:sre). Default >=2 distinct;
                             a single-reviewer convergence claim is refused.
  --with-agents / --only-agents  Add / route to local agents (fed the same
                             review prompt, told to use web research) as reviewers
  --deep-research | --deep-think | --instant  Query modality per review
                             (default: deep-think — it matches the proven manual review flow, and
                             deep research is much slower). Orthogonal to reviewer identity.
  --loop <MODE>              agentic (default, a supervising agent drives every step,
                             and ends its own turn) | smart (the fixed round, with a
                             mostly-stateless Manager deciding between rounds:
                             continue, rotate lenses, force a consolidation pass, or
                             stop) | rigid (the fixed round on a fixed cadence).
                             In both fixed modes the stop is the mechanical
                             convergence gate, re-read from the durable ledger after
                             each round: a Manager `stop` ends the work and never
                             certifies it.
  --until-converged          Run to the convergence gate (default)
  --rounds <N>               Cap the number of rounds instead
  --sandbox / --working-copy Standard workspace isolation (see `ah implement`);
                             the loop is isolation-agnostic (worktree optional)
  --delivery <commit|no-commit|branch|pr>
                             How each round's applied edits reach you (default:
                             commit). `commit` commits the round on the current
                             branch; `no-commit` leaves the edits uncommitted in
                             the working copy for review and records the
                             `(no-commit)` sentinel as the round's
                             `:checkpoint_commit:`; `branch` commits each round
                             on `spec-refine/<project>`; `pr` does `branch` and
                             then prepares a pull request (best-effort `gh`,
                             degrading to `branch` when `gh` is absent).
                             Orthogonal to `--working-copy`, which governs where
                             the campaign RUNS rather than how its edits arrive.
  --delivery-branch-suffix <SUFFIX>
                             Disambiguate concurrent `--delivery branch|pr`
                             campaigns: the branch becomes
                             `spec-refine/<project>-<suffix>`.

OUTPUT FILES
  specs/Public/<Project>/*.md                 Generated / refined spec suite
  specs/Public/<Project>/Spec-Index.md        Index of all produced spec files
  .spec-refinement/<project>.milestones.org   Durable refinement ledger, milestone-file format (refine)

CONFIGURATION
  [spec]
  mode = "quick"
  output-dir = "specs/Public/"
  # Subsystems are named bundles — see [bundles.*] and `ah bundle`.
```

> **This `--delivery` is not [`ah task`'s](#ah-task).**
> The flag names collide; the vocabularies are disjoint and stay that way. A
> refinement campaign's `--delivery` is a **per-round checkpoint policy inside a
> campaign that is still running** — it answers "where do the edits round 3 just
> applied end up?" A task's `--delivery` is a **hand-off policy for a finished
> result** — it answers "how do I receive the work?" Neither value set means
> anything in the other's position: a campaign cannot deliver round 3 as a
> `patch` and then continue, and a task whose whole product is the deliverable
> has nothing to leave `no-commit`. `branch` and `pr` appear in both and mean
> what they say in each, which is why the collision is easy to miss and worth
> stating. `ah plan refine` and `ah research refine` are refinement campaigns and
> take the campaign vocabulary.

```bash
# Generate specs from scratch (shortcut for `ah spec new`)
ah spec "Build me a clone of product P with features X, Y, Z"

# Deep generation, which hands off to the refinement campaign
ah spec new --deep "New billing and subscription module"

# Refine one subsystem bundle to convergence with two independent reviewers
ah spec refine commercial-model --reviewers chatgpt,gemini

# Inspect convergence signals across subsystems
ah spec status
```

#### ah plan (milestone plan lifecycle)

`ah plan` follows the same lifecycle shape as `ah spec` and `ah research`:
**generation** (`new`) is a rigid/quick pass, **refinement** (`refine`) is a first-class
agentic campaign that drives an existing plan to its convergence gate. The plan's
convergence criterion is milestone-graph coherence (dependencies sound, every deliverable
covered by a verification, ordering respects priorities). `ah plan refine` reuses the
`ah implement --loop agentic` runtime exactly as `ah spec refine` does.

```text
ah plan new [OPTIONS]                       # rigid/quick — generate a milestone plan
ah plan refine [OPTIONS] [<milestone-glob>] # agentic (default) — drive to the coherence gate
ah plan status                              # render the plan-refinement ledger

SYNOPSIS
  ah plan --from-spec specs/Public/figma-clone/ --from-features specs/features/  # == plan new
  ah plan new --milestones 5
  ah plan refine --until-converged

DESCRIPTION
  new          Generate a .milestones.org file from feature catalogs and
               specifications: an AI agent analyzes the feature graph,
               determines implementation order from dependencies/priorities,
               and produces a structured milestone plan.
  refine       Review an existing plan against its specs/features and drive it
               to the coherence gate (agentic by default): re-review for gaps,
               apply fixes, consolidate, gate. Resumable via a durable ledger.
  status       Render coherence signals from the ledger.

OPTIONS (new)
  --from-spec <DIR>          Directory containing spec files
  --from-features <DIR>      Directory containing feature catalog files
  --milestones <N>           Target milestone count (default: auto)
  --output <FILE>            Output file (default: plan.milestones.org)

OPTIONS (refine)
  --loop <MODE>              agentic (default) | rigid (weaker deterministic fallback)
  --until-converged          Run to the coherence gate (default)
  --rounds <N>               Cap the number of rounds instead
  --sandbox / --working-copy Standard workspace isolation (see `ah implement`)
  --delivery <commit|no-commit|branch|pr>
                             Per-round checkpoint policy; the campaign
                             vocabulary, identical to `ah spec refine`'s
  --delivery-branch-suffix <SUFFIX>
                             Disambiguate concurrent branch campaigns

  # `--iterations {1|auto|N}` is a backward-compatible shorthand spanning new+refine:
  #   1    == `new` only, no refine pass         (equivalent to `--loop rigid`, draft-only)
  #   auto == generate then refine to the gate   (equivalent to `--loop agentic --until-converged`)
  #   N    == generate then N refine rounds       (equivalent to `--rounds N`)

SHARED
  --task-executor <ENGINE>   native | agent-harbor (ah) | manager-harness (mh).
                             Default: agent-harbor (so --auto-answer defaults to `all`).
  --auto-answer <CATEGORIES> Categories AH may answer automatically (all modes; see note).

OUTPUT FILES
  plan.milestones.org        Milestone plan with deliverables and verification

CONFIGURATION
  [plan]
  default-milestones = 5
```

```bash
# Generate a plan from specs and features (bare `ah plan` == `ah plan new`)
ah plan --from-spec specs/Public/figma-clone/ \
       --from-features specs/Public/figma-clone/features/

# Generate with a specific milestone count
ah plan new --from-spec specs/Public/my-project/ --milestones 8

# Drive an existing plan to its coherence gate
ah plan refine --until-converged
```

Like `ah task`, `ah plan` defaults its execution engine to `agent-harbor` (`--task-executor`)
and therefore defaults `--auto-answer` to `all`. The consent boundary applies to **all**
modes, including the one-shot `ah plan new`: if generation raises a blocking question, the
Manager's context is assembled on demand at that point and the boundary is applied. See the
`ah task` notes above, [Configuration.md](Configuration.md#manager-section), and
[Agent-Question-Automation.md](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob).

> Implementation note: the `ah plan` clap surface currently exposes the single-command form;
> the `new`/`refine` split above is the target shape shared with `ah spec`/`ah research`.

#### ah implement (milestone execution)

```text
ah implement [OPTIONS] [FILE] [MILESTONE_RANGE] [GUIDANCE]

SYNOPSIS
  ah implement
  ah implement M3
  ah implement M3-M5
  ah implement --dry-run
  ah implement <file>                       # plan file as first positional
  ah implement <file> M3                     # file + single milestone
  ah implement <file> M3 "<guidance>"        # file + milestone + sub-agent brief
  ah implement --loop=agentic <file>         # agentic campaign over <file>

DESCRIPTION
  Run the standard implementation loop for a milestones plan. Orchestrates:
  implementation -> review -> supervisor loop. Supports implementing the
  full plan or specific milestones.

  Review happens at two places, and they are different things. WITHIN an
  iteration, independent reviewer SESSIONS read the working tree through
  distinct lenses and each writes its own findings file for the supervisor.
  AT the milestone boundary, the loop shells out to
  `ah review milestone <ID> <FILE>`, which runs the integrity + completion gate
  and closes the milestone only if every gate passes. All four `--loop` modes
  use that one boundary command; a refusal sends the loop back to the
  implementer and never flips `:status:`.

  The plan path may be an inline `.milestones.org` file, an indexed milestone
  wiki root, or a split-only milestone directory. For wiki inputs,
  `ah implement` extracts the ordered execution list from the authoritative
  `* Milestones` stubs, `* Milestone Index` table, or per-page
  `:milestone_order:` metadata defined in `ah-lib/specs/Milestones-Files.md`,
  then proceeds through that normalized list as if it had come from a single
  inline file.

  Every `--loop` mode runs on the Generalized Workflow Engine: `ah implement`
  normalizes its flags and hands the campaign to `ah exec implement`, whose
  router picks the loop script for the mode (`ah-lib/loops/{rigid,smart,
  agentic,program}/implement.ts`). The loop body — which phases run, in what
  order, from which prompt template — is therefore an ah-lib asset an operator
  can override with `--ah-lib` / `--ah-lib-overlay` rather than a compiled-in
  pipeline. Milestone selection (`M3`, `M3-M5`, bare) is resolved there too, by
  the workflow SDK, so the selector has exactly one implementation.

  Two argument combinations keep the older native `packages/loop-driver` path,
  because each names behaviour the engine has no equivalent for:
  `--milestone-strategy backlog` (Axis B's curated-backlog sub-agent loop,
  including `auto` resolving to it from a `:complexity: large` milestone), and
  `--mode transparent`, whose contract is to copy that driver's source into a
  per-task workspace so it can be edited for the run. `--loop agentic` is never
  affected by either: it launches a supervising agent and never used the loop
  driver.

ARGUMENTS
  FILE                  Optional milestone file (or wiki root / split dir) as
                        the FIRST positional. Recognized when the token is a
                        path or carries a `.org` extension. Equivalent to
                        `-f <FILE>`; the documented agentic inner-spawn form
                        `ah implement <file> <milestone> "<guidance>"` relies on
                        this. When `-f/--file` is given explicitly, the leading
                        positional is treated as MILESTONE_RANGE instead.
  MILESTONE_RANGE       Specific milestone (M3) or range (M3-M5).
                        For wiki roots, ranges are resolved against the
                        extracted ordered milestone list. Omit to run all
                        pending milestones.
  GUIDANCE              Optional trailing sub-agent brief for a single-milestone
                        run (ignored for ranges / whole-plan runs).

OPTIONS
  -f, --file <PATH>     Milestone file or split milestone directory to execute
                        (default: plan.milestones.org)
  --agent <TYPE>        Agent software to use (default: claude)
  --dry-run             Show execution plan without executing

                        NOT IMPLEMENTED — WITHDRAWN: `--parallel` (run independent
                        milestones in parallel). This block used to list it while
                        the binary rejected it with `unexpected argument`.
                        WITHDRAWN by M32 rather than left open: `ah implement`
                        runs every phase of a milestone in ONE working copy, and
                        two milestone IMPLEMENTERS in one tree is the interference
                        case `Task-Orchestration-SDK.md` warns about — a node is
                        not a pure function of its inputs, so the absence of a
                        data dependency is not the absence of interference. Making
                        it safe means a workspace per milestone plus a merge, i.e.
                        routing `ah implement` onto the M16/M18 graph pipeline;
                        that is a port, not a flag. Reason recorded under M32 of
                        `ah-workflow-commands.milestones.org`. This absence is
                        asserted by `ah-cli`'s `cli_doc_flag_parity` test, so the
                        flag cannot reappear in the binary while this note stands.
  --pin-agent           Make `--agent` a HARD restriction rather than a soft
                        default: exports `AH_FORCE_AGENT`, which overrides even an
                        explicit `--agent` on a command the campaign spawns. Use
                        when only one agent is available/authenticated.
  --model <NAME>        Model override passed to the launched agent sessions.
  --mode <MODE>         `opaque` (default) uses the installed loop driver;
                        `transparent` copies that driver's source into a per-task
                        workspace so it can be edited for the run. `transparent` is
                        one of the two argument combinations that keep the native
                        `packages/loop-driver` path (see DESCRIPTION).
  --no-sandbox          Disable the sandbox (enabled by default). Threaded
                        explicitly through to REST task creation so a no-sandbox
                        run is stated by the operator rather than inherited as an
                        accidental default.
  --working-copy <MODE> Filesystem isolation for the campaign's workspace:
                        `auto|cow-overlay|worktree|in-place` (the legacy alias
                        `isolated` decodes to `auto`). Mapped to the loop driver's
                        `--working-copy-mode`. (default: in-place)
  --timeout <MS>        Optional per-session wall-clock deadline in milliseconds
                        (integer 1..2147483647).
                        Omit it for the default unbounded behavior: implementation,
                        coordination, reviewer, supervisor, heartbeat, and
                        program-authoring sessions wait for terminal lifecycle
                        state, cancellation, or process/transport failure, with no
                        deadline timer. An explicit deadline cancels a session that
                        is still active when it expires. Session-based rigid, smart,
                        and program loops support this option; agentic mode rejects
                        it because its live supervisor is governed by process
                        liveness and the relaunch watchdog instead. The retained
                        native loop-driver path also honors an explicit value. In
                        curated-backlog direct-agent mode, expiry terminates the
                        child as an iteration cap so the outer restart can resume
                        from the work already produced.
  --max-retries <N>     Max implement->review iterations per milestone before the
                        loop gives up on it. Threaded to the loop driver's
                        `--max-iterations`. NO CLI DEFAULT: when omitted, the loop
                        driver's own default applies.
  --loop <MODE>         Outer-loop mode (Axis A):
                          rigid   - hardcoded implementation->review->supervisor
                                    loop (deterministic control flow)
                          smart   - the rigid loop plus a mostly-stateless Manager
                                    agent that injects judgment at decision points
                          agentic - a capable agent session drives the whole
                                    process with no fixed loop, deciding each step
                                    live using `ah` commands and spawning sub-agents
                          program - the Manager writes a deterministic loop program
                                    for the task (given the SDK + workflow examples),
                                    which then runs (Transparent-Mode authoring)
                        (default: rigid)
  --milestone-strategy <MODE>
                        Inner per-milestone loop (Axis B). Review is NOT part of
                        the inner loop — the Axis-A outer loop reviews and runs the
                        `ah milestone complete` gate once the inner loop reports the
                        milestone done. Also settable via the REST task-launch API.
                          backlog - the "milestone file is the backlog" engine
                                    driven by the fixed loop driver (deterministic,
                                    cheaper, no live stop judgment beyond the gate)
                          single  - one implementer session per milestone (cheapest;
                                    for trivial milestones)
                          auto    - (default) pick from the milestone's :complexity:
                                    property (`large` -> backlog, otherwise single)
                        (default: auto)

                        NOT ACCEPTED TODAY: `agentic-backlog` — an AGENT driving
                        the milestone and curating the backlog itself. It is the
                        Axis-B strategy `packages/loop-driver` calls CUSTOM, and
                        it is reachable only through the retained native path;
                        `ah implement --milestone-strategy agentic-backlog` is
                        refused by clap. Porting it to ah-lib is recorded as an
                        open item under M10 of `ah-workflow-commands.milestones.org`.

                        NOT IMPLEMENTED: `--task-executor <ENGINE>`. This block
                        used to list it as `native | agent-harbor | manager-harness`
                        with an `agent-harbor` default; the binary answers
                        `unexpected argument '--task-executor'`. It is not merely
                        unwired — `ah implement` IS the orchestrated loop, and
                        `ImplementArgs::effective_engine()` returns the
                        `agent-harbor` engine unconditionally, so `native` and
                        `manager-harness` name shapes this command has no meaning
                        for. Corrected by M32 against the binary. The
                        engine-derived `--auto-answer` default below is what the
                        fixed engine buys you, and it is real.
  --auto-answer <CATEGORIES>  Categories AH may answer automatically (see `ah task`
                        and Configuration.md). Engine-derived default: `all` under
                        the default agent-harbor engine.
  --allow-unverified-program  Run a `--loop program` artifact this campaign did
                        not author. `--loop program` persists the Manager-authored
                        loop to `.ah/program-authoring/task-loop.mjs` and reuses it on
                        a later run,
                        which is what makes an operator's edits to it survive. But
                        that is an ordinary path in the workspace: a program
                        committed to the repository, or left by another campaign,
                        sits there too, and running it hands it this run's
                        task-scoped SDK credential. So an artifact is reused
                        silently only when the loop authored it for THIS plan and
                        milestone selection, and is refused otherwise until this
                        flag accepts it. A hand-edited program is NOT refused —
                        only reported. Whatever runs is printed first; `--dry-run`
                        prints the artifact already present and says whether a real
                        run would reuse or refuse it.

OUTPUT FILES
  Code changes per milestone
  Review JSON files per milestone boundary
  Updated milestone status in .milestones.org. For indexed milestone wiki
  plans, status updates are written to both the root execution index and the
  selected detail page. For split-only directories, updates are written to the
  selected detail page.

CONFIGURATION
  NOT IMPLEMENTED: there is no `[implement]` config section. This block used to
  show one (`agent`, `max-retries`, `parallel`, `loop`, `milestone-strategy`),
  and nothing reads it: no `[implement]` table exists in `ah-config-types`,
  `crates/ah-cli/src/config.rs` or `Configuration.md`, so every key in it was
  silently ignored. Two of the five were also wrong on their own terms —
  `parallel` names a flag that does not exist (see the `--parallel` note above),
  and `milestone-strategy = "agentic-backlog"` named a default the binary does
  not accept as a value at all (the real default is `auto`). Removed by M32
  against the binary; `ah implement` is configured by its flags, plus the
  `AH_AGENT` env fallback behind `--agent`.
```

`ah implement` executes a **single milestone campaign** (all milestones in the
plan, or a selected milestone/range). It is Level 2 of the two execution levels
described in [Long-Horizon Task Execution → Execution Levels and the
Rigid↔Dynamic Spectrum](Long-Horizon-Task-Execution.md#execution-levels-and-the-rigiddynamic-spectrum);
it is invoked either by the planning workflow's implementation phase or directly
by a user. `--loop` selects a point on the rigid↔dynamic spectrum (Axis A) and
`--milestone-strategy` selects the inner per-milestone strategy (Axis B).
Milestone closure is performed by
[`ah review milestone`](#ah-review-milestone) — which delegates to the same
check-then-close logic as [`ah milestone complete`](#ah-milestone-complete) —
not by editing `:status:` directly.

```bash
# Execute all pending milestones
ah implement

# Execute a specific milestone
ah implement M3

# Execute a range
ah implement M3-M5

# Preview what would happen
ah implement --dry-run

# Use a specific agent and plan file
ah implement --agent codex --file specs/Public/MVP.milestones.org
```

#### Multi-provider output format

**Single provider**: Stream directly to stdout (same as ask-expert).

**Multiple providers** (`--all`):

```
[ChatGPT] (gpt-4o, 3.2s)
────────────────────────────────────────
<response>

[Claude] (claude-4-sonnet, 2.8s)
────────────────────────────────────────
<response>
```

**JSON mode** (`--json`):

```json
{
  "question": "...",
  "results": [
    {
      "provider": "chatgpt",
      "content": "...",
      "model": "gpt-4o",
      "duration_ms": 3200,
      "error": null
    },
    {
      "provider": "claude",
      "content": "...",
      "model": "claude-4-sonnet",
      "duration_ms": 2800,
      "error": null
    }
  ]
}
```

### 9b) Cloud LLM Chat & Agent (`ah chat`, `ah cloud-agent`)

Commands for interactive chat sessions and cloud LLM agent integration using
the browser automation infrastructure.

#### ah chat

```text
ah chat [OPTIONS]

SYNOPSIS
  ah chat
  ah chat --service claude
  ah chat --service chatgpt --model gpt-4o

DESCRIPTION
  Launch an interactive chat session with a cloud LLM service using the
  Agent Activity UI. The cloud LLM (Claude, ChatGPT, Gemini, Grok) is
  accessed through the browser automation infrastructure and wrapped as
  an ACP agent, allowing it to be paired with the standard Agent Activity
  UI for a rich interactive experience.

  This is equivalent to launching a cloud LLM as an ACP agent and then
  connecting the Agent Activity UI to it. The session appears in the
  task feed and supports all standard Agent Harbor features: event
  streaming, session recording, and workspace integration.

OPTIONS
  --service <SERVICE>        Cloud service (chatgpt, claude, gemini, grok)
                             Default: first service with authenticated profile
  --model <MODEL>            Request specific model (service-dependent)
  --browser-profile <NAME>   Browser profile for auth
  --workspace <PATH>         Workspace root (default: current directory)

CONFIGURATION
  [chat]
  service-preference = ["claude", "chatgpt", "gemini", "grok"]
  browser-profile = "default"
```

```bash
# Interactive chat with Claude
ah chat --service claude

# Chat with ChatGPT using a specific model
ah chat --service chatgpt --model gpt-4o
```

#### ah cloud-agent

```text
ah cloud-agent [OPTIONS]

SYNOPSIS
  ah cloud-agent --service claude
  ah cloud-agent --service chatgpt --harness coding
  ah cloud-agent --service gemini --harness delegating

DESCRIPTION
  Launch a cloud LLM service as an ACP-compatible agent. The cloud LLM is
  accessed through the browser automation infrastructure and exposed as an
  ACP server over stdio. This allows any ACP client (TUI, WebUI, other
  harnesses) to interact with the cloud LLM as if it were a local agent.

  Three harness modes are available:

  - coding:      The LLM generates JavaScript code calling h.run(), h.read(),
                 h.write(), h.done() to solve coding tasks directly.
  - delegating:  The LLM generates JavaScript code calling d.spawnAgent(),
                 d.waitForAgent() to coordinate multiple sub-agents.
  - manager:     The LLM generates JavaScript code calling m.createSession(),
                 m.subscribeToSession() to orchestrate long-horizon tasks.
  - chat:        Plain ACP chat mode (no harness, just message exchange).

  The agent communicates via ACP JSON-RPC 2.0 over stdio, making it
  composable with all Agent Harbor infrastructure.

OPTIONS
  --service <SERVICE>        Cloud service (chatgpt, claude, gemini, grok)
                             Default: first service with authenticated profile
  --harness <MODE>           Harness mode: coding, delegating, manager, chat
                             Default: chat
  --model <MODEL>            Request specific model
  --browser-profile <NAME>   Browser profile for auth
  --workspace <PATH>         Workspace root (default: current directory)
  --task <TEXT>               Task description (required for coding/delegating/manager)
  --task-file <FILE>         Read task from file
  --max-turns <N>            Maximum agent loop turns (default: 50)

CONFIGURATION
  [cloud-agent]
  service-preference = ["claude", "chatgpt", "gemini", "grok"]
  default-harness = "chat"
  browser-profile = "default"
  max-turns = 50
```

```bash
# Launch Claude as an ACP chat agent
ah cloud-agent --service claude

# Launch ChatGPT as a coding agent for a task
ah cloud-agent --service chatgpt --harness coding --task "Fix the auth bug"

# Launch Gemini as a delegating agent
ah cloud-agent --service gemini --harness delegating --task-file task.md

# Use as an ACP server for other tools
ah cloud-agent --service claude | ah acp --stdin
```

### 10) Server & Executor

The `ah server` command group hosts the single per-host long-lived Agent
Harbor server. As of SC2 (see [AH-Server-Consolidation.plan.org](AH-Server-Consolidation.plan.org)),
the historically separate `ah daemon serve` and `ah server start` processes
have been collapsed into ONE process that owns:

- the REST/SSE API (for UIs, the local CLI, and remote `ah` invocations);
- the fleet QUIC service (executors enrol via this endpoint per
  [Executor-Enrollment.md](Executor-Enrollment.md));
- the ACP gateway (the daemon's UDS bridge to ACP clients);
- the recording aggregator (AHR upload + task-manager UDS);
- the daemon control socket;
- the auto-daemonization PID file.

Every subsystem anchors at the SAME in-process SVID CA, so executors that
enrol via the fleet QUIC port can dial back through any of the listeners
without a second trust-root negotiation. The single-topology architecture
is the contract documented in [REST-Service/API.md §"Single-topology
architecture"](REST-Service/API.md#single-topology-architecture); SC2
makes the host topology match.

See also: [AH-Server-Consolidation.plan.org](AH-Server-Consolidation.plan.org),
[Project-VM-Recipes.md](Project-VM-Recipes.md),
[Auto-Daemonization.md](Auto-Daemonization.md).

#### ah server start

```text
ah server start [OPTIONS]

DESCRIPTION
  Boot the unified Agent Harbor server. With no flags, this brings up a
  complete loopback workstation: REST listener on 127.0.0.1:<auto-port>
  + fleet QUIC service on 127.0.0.1:<auto-port> + ACP UDS + recording
  aggregator + control socket + PID file. SC2 made `ah server start` the
  canonical way to launch the host server; the legacy flat form
  `ah server <access-point-flags>` (without `start`) is preserved as a
  backwards-compatibility shim and routes through the same handler.

OPTIONS (REST listener — SC2)
  --rest-host <IpAddr>        Bind address for the REST/SSE listener.
                              Honors AH_REST_HOST. Default: 127.0.0.1.
  --rest-port <u16>           REST listener port. Honors AH_REST_PORT.
                              When unset, the unified server allocates
                              the first free port starting at 3001.
  --no-rest                   (hidden) Disable the REST listener. The
                              process still binds the ACP UDS and, when
                              `--fleet-listen` is set, the fleet QUIC
                              service. The legacy `webui.pid` shim is
                              NOT written. Intended for test/dev
                              configurations only.

OPTIONS (fleet QUIC service)
  --fleet-listen <ADDR>       Address (host:port) to bind the fleet QUIC
                              endpoint that enrolled executors dial.
                              When `ah server start` is invoked without
                              `--no-access-point-loop`, SC2 fills in
                              `127.0.0.1:0` (OS-allocated port on
                              loopback) if the flag is omitted. Pass an
                              explicit `0.0.0.0:4433` for production
                              deployments that need a stable fleet
                              address.
  --fleet-name <NAME>         Fleet name reported in inventory responses.
  --fleet-config <PATH>       YAML/JSON file with follower definitions
                              used for inventory resolution.
  --fleet-connect-listen <ADDR>
                              HTTP CONNECT listener for SSH/Mutagen
                              tunnels to enrolled executors (e.g.
                              `0.0.0.0:8443`). When set, clients can
                              use `ssh -o ProxyCommand="nc -X connect
                              -x <addr> %h %p" executor-hostname`.
  --db-path <PATH>            SQLite file for fleet state persistence
                              (executor feature inventory; feature-set
                              hashes; per-feature health updates). When
                              omitted, the server runs in-memory only —
                              suitable for short-lived ACP-only
                              deployments.

OPTIONS (server identity — fleet QUIC TLS)
  --server-identity <MODE>    Identity provider for the fleet QUIC
                              service. Values: `dev` (self-signed +
                              ephemeral CA — default), `files`, `spiffe`.
  --server-cert <PATH>        [files] PEM server certificate.
                              Requires --server-key. SC22 D2: may be
                              omitted when --server-ca-cert is set,
                              in which case the fleet QUIC leaf is
                              minted fresh from the shared CA.
  --server-key <PATH>         [files] PEM private key.
                              Requires --server-cert.
  --server-ca <PATH>          [files] PEM CA bundle to verify enrolled
                              executors against.
  --server-ca-cert <PATH>     SC22 D2: PEM-encoded CA certificate used
                              to sign SVIDs handed out via
                              `POST /api/v1/executors/enroll`. Honored
                              in `files` and `spiffe` modes; ignored
                              in `dev`. When set together with
                              `--server-ca-key`, the in-process
                              SvidIssuer + the fleet QUIC leaf cert
                              both chain to THIS CA, so the
                              enrolled-executor SVID and the QUIC
                              server cert share a trust root without
                              operator-managed PEM rotation between
                              the two subsystems.
  --server-ca-key <PATH>      [files|spiffe] PEM-encoded private key
                              matching `--server-ca-cert`. Required
                              when `--server-ca-cert` is set.
  --server-spiffe-socket <PATH>
                              [spiffe] Path to the SPIFFE Workload API
                              Unix socket.
  --server-spiffe-id <SPIFFE> [spiffe] Expected SPIFFE ID for the
                              access point's own SVID (e.g.
                              `spiffe://example.org/ah/serve`).
  --executor-san-dns <NAME>   DNS-SAN entry permitted in executor
                              certificates (repeatable; wildcards OK).
  --executor-san-uri <URI>    URI-SAN entry permitted in executor
                              certificates (repeatable; `*` suffix
                              supported).
  --executor-spiffe-prefix <PREFIX>
                              Convenience: appends `/*` automatically
                              when forming an allowed URI SAN.

OPTIONS (ACP access-point)
  --acp-uds <PATH>            Unix-domain socket for ACP clients
                              (default: platform-specific).
  --acp-agent-cmd <CMD>       Launch an external ACP-capable agent
                              process (repeatable, shell-split).
  --acp-standard-agents <BOOL>
                              Auto-discover well-known ACP agents
                              (`opencode-local`, `goose`) on PATH and
                              add them to the launch list. Default: true.

OPTIONS (filesystem snapshots / agents)
  --fs-snapshots <PROVIDER>   Filesystem snapshot provider for workspace
                              isolation (see global flag for values).
                              Default: auto.
  --default-llm-provider-url <URL>
                              Default LLM provider URL forwarded to all
                              spawned agents that omit `llmProvider`.
                              Used in E2E tests to route every agent
                              through the LlmMockServer.

OPTIONS (developer aids)
  --dump-openapi              Render the OpenAPI 3.x JSON for the
                              ah-rest-api-contract types to stdout
                              and exit. Useful for publishing the API
                              spec or for client codegen.

OPTIONS (hidden / internal — used by the auto-daemonization spawner)
  --no-access-point-loop      Skip the ACP+fleet listener loops; run
                              only the daemon-style services (REST +
                              control socket + recording aggregator +
                              ACP-bridge socket + PID file). Set by the
                              auto-daemonization spawn target so the
                              spawned process behaves identically to
                              the pre-SC2 `ah daemon serve`.
  --idle-timeout <SECS>       Idle-shutdown timer forwarded to the
                              unified server's accept loop.
                              Default: 86400 (24 h).
  --remote-server <URL>       Upstream URL the daemon's ACP gateway
                              forwards to when `--no-access-point-loop`
                              is set. Matches `ah daemon serve
                              --remote-server`.
```

BEHAVIOR:

- The SC2 default path runs the access-point loop AND fills in
  `--fleet-listen 127.0.0.1:0` when the flag is omitted, so a bare
  `ah server start` boots BOTH the REST listener and the fleet QUIC
  service. Production deployments that want a stable fleet address must
  pass `--fleet-listen <addr>` explicitly.
- The auto-daemonization spawner (used by `ah webui`, `ah tui`,
  REST-backed `ah session` commands, and the ACP fallback path) invokes
  `ah server start --no-access-point-loop` to opt into the legacy daemon
  shape — REST + control socket + recording aggregator + ACP-bridge socket,
  no fleet QUIC.
- The PID file's canonical name is `server.pid` (SC2 (B)). A
  backward-compatible `daemon.pid` shim is written next to it with
  identical contents and removed atomically on graceful shutdown so
  pre-SC2 clients that hard-coded the legacy path keep working.
- All advertised UDS paths (ACP, control socket, task-manager) must be
  bound before the PID file is written.
- When `--server-identity dev` is in effect, dev-mode TLS bypass on the
  client side is gated by `AH_INSECURE_TLS=1` (see ENVIRONMENT below).

Backward-compatible flat form:

```text
ah server [OPTIONS]
```

When invoked without a subcommand, `ah server` accepts the same flag set
as `ah server start` and applies the SC2 unified-server defaults. This
preserves every pre-SC2 invocation in scripts and the E2E test harness.

ENVIRONMENT (set on the client side):

- `AH_REST_HOST` / `AH_REST_PORT` — REST host/port overrides honoured
  by the `--rest-host` / `--rest-port` flags.
- `AH_INSECURE_TLS=1` — dev-mode TLS bypass for REST and fleet
  listeners. Only honoured when the server is started in
  `--server-identity dev` mode. Used by SC8 demos against the local
  dev server.
- `AH_FLEET_SERVER_HOST_HINT` — overrides the hostname embedded in the
  fleet QUIC server's SPIFFE leaf SVID. Useful when the access point
  binds `0.0.0.0` and clients dial it by a non-default name.
- `AH_FLEET_SERVER_EXTRA_SANS` — comma-separated list of extra IPs/DNS
  names to attach as Subject Alt Names on the fleet QUIC leaf cert.

#### ah daemon serve (deprecated alias)

```text
ah daemon serve [OPTIONS]
```

DESCRIPTION

> **Deprecated since SC2 (C).** `ah daemon serve` is now an alias for
> `ah server start --no-access-point-loop`. The binary prints a
> deprecation warning to stderr on startup and forwards every argument
> through the unified server runtime. The alias will be removed in the
> next release; migrate scripts to `ah server start` directly.

The full pre-SC2 flag set (`--pid-file`, `--control-sock`, `--acp-sock`,
`--no-acp`, `--task-manager-sock`, `--no-recording`, `--recordings-dir`,
`--webui-pid-file`, `--upgrade-from`, `--remote-server`,
`--target-tokens-per-sec`, `--idle-timeout`, `--rest-host`, `--rest-port`,
`--no-rest`) is preserved verbatim and re-mapped onto the SC2
`UnifiedServerConfig`. The daemon's `webui.pid` shim is still written
when REST is enabled, for backward compatibility with older webui
clients.

NOTE: Legacy ACP transport flags (`--acp-uds`, `--acp-ws`) that
historically appeared on `ah server` directly are preserved on the
access-point handler; see `ah server start` above.

#### ah daemon autostart / ah daemon remote-tasks

```text
ah daemon autostart    <enable|disable|status> [--json]
ah daemon remote-tasks <enable|disable|status> [--json]

DESCRIPTION
  The two user-facing switches for how Agent Harbor runs on this computer.
  Onboarding presents both as checkboxes, on by default; these commands are the
  contract the wizard and the GUI settings call, and the way to change either
  afterwards.

  Neither command installs software. Service artifacts are laid down once by
  the installer or the OS package, with the privileges that step already has
  (see Packaging.md). These commands activate *modes* of already-installed
  software: `autostart` writes a per-user login registration, `remote-tasks`
  writes a config key and reconciles a data row. Neither prompts for a
  password. The full mode model — including the modes onboarding does not ask
  about, quick-launch shortcuts and always-on voice — is in Auto-Daemonization.md
  §"Resident modes".

ah daemon autostart
  "Start Agent Harbor automatically when this computer starts."

  Activates the per-user login registration so the daemon, and the Tier-1
  launcher and tray it hosts, come up without the user asking. With it off,
  every `ah` command still spawns the daemon on demand — that is the floor, not
  a degraded mode.

  Registration per platform, through the same three backends
  `crates/ah-tier1/src/autostart.rs` already implements:
    macOS    ~/Library/LaunchAgents/<label>.plist + launchctl bootstrap gui/<uid>
    Linux    $XDG_CONFIG_HOME/systemd/user/<unit> + systemctl --user enable --now
    Windows  HKCU\Software\Microsoft\Windows\CurrentVersion\Run

  On Linux with user lingering disabled the command reports that Agent Harbor
  will start at login rather than at boot and prints the `loginctl enable-linger`
  command; it never runs it, because lingering is a system-level policy change.

ah daemon remote-tasks
  "Let me start tasks on this computer from anywhere."

  Controls whether the daemon keeps an automatic executor enrollment live with
  the server you are signed in to, so agent sessions can be started here from
  the web dashboard or another machine (Executor-Enrollment.md §2.4). Sets
  `daemon.accept-remote-tasks` and pokes the running daemon to reconcile
  immediately.

  Turning it off does NOT make the machine local-only: the platform session,
  credential sync, the fleet view, and `ah session attach` to sessions on other
  machines all keep working. This machine simply contributes no capacity. It
  does not affect `ah enroll install` rows, which stay operator-managed.

  `status` reports enabled | disabled | not-signed-in | policy-denied, plus the
  live enrollment state when there is one.

OPTIONS
  --json                     Emit the mode report as JSON instead of text. The
                             report carries the resolved state of the mode, not
                             an echo of the request, so a change that could not
                             be applied is visible rather than assumed.

SHARED NOTES
  - No privilege escalation, ever. A platform with no non-elevating per-user
    mechanism reports `unsupported` for `autostart`; `enable` then fails with
    that reason rather than escalating.
  - `enable` is idempotent and self-healing: a registration pointing at a stale
    binary path (after an upgrade or a new Nix generation) is rewritten in
    place on the next `enable` or daemon start.
  - `status` reports what the platform supervisor and the daemon actually say,
    not what AH last wrote — a registration removed behind AH's back reads
    `disabled`, and a build whose package ships no resident unit reads
    `unmanaged`.
  - Both off is a supported configuration. Nothing in the product treats it as
    an error state to nag about.
  - `autostart` is orthogonal to `daemon.idleTimeoutSecs`: a machine may start
    the daemon at login and still let it idle out.
```

#### ah server enrollment-agent

```text
ah server enrollment-agent [OPTIONS]

DESCRIPTION
  Run the per-host enrollment-daemon. The daemon reads
  `$STATE/agent-harbor/enrollment-daemon/enrollments.toml`, maintains one
  internal QUIC connection per enrollment, and serves the control-socket
  protocol that `ah enroll {reload,status,pause,resume,…}` uses to drive
  hot-reload without restarting the daemon.

OPTIONS
  --state-dir <PATH>         Override `$STATE/agent-harbor/enrollment-daemon`
                             for this invocation (default: the
                             `enrollment.state-dir` config key, else
                             $XDG_STATE_HOME-derived). A value that disagrees
                             with the config key logs a warning: the per-user
                             daemon resolves the key, so the host ends up with
                             two registries instead of one.
  --control-socket <PATH>    Override
                             `$RUNTIME/agent-harbor/enrollment-daemon.ctl.sock`
                             (default: $XDG_RUNTIME_DIR-derived).
```

BEHAVIOR (M9 skeleton):

- Reads `enrollments.toml` at startup and on every `reload` verb,
  diffing the in-memory pool against the new file. Added entries spawn
  a new internal task; removed entries are torn down; unchanged entries
  keep their existing connection.
- Binds the control socket at `$RUNTIME/agent-harbor/enrollment-daemon.ctl.sock`.
  M9 uses mode `0600` (daemon-only); M11 widens this to
  `srw-rw---- ah-enroll:ah-enroll-admin`.
- M9 logs `"would connect to <url>"` per entry; the real per-enrollment
  QUIC multiplexer lands in M10.

#### ah server install (macOS only)

```text
ah server install [--launch-at-login | --system] [--dry-run]

DESCRIPTION
  Install the unified Agent Harbor server as a macOS launchd unit so it
  comes up automatically. Exactly one mode flag is required:

  --launch-at-login   Install as a per-user LaunchAgent under
                      ~/Library/LaunchAgents/com.agent-harbor.server.plist
                      and `launchctl bootstrap gui/<uid> <plist>`.
                      Use this for single-user developer workstations
                      where the server should track the user's login
                      state.

  --system            Install as a system-wide LaunchDaemon under
                      /Library/LaunchDaemons/com.agent-harbor.server.plist
                      and `launchctl bootstrap system <plist>`. Requires
                      root (re-run with `sudo`). Use this for shared /
                      multi-user workstations or production hosts where
                      the server must be available before any user logs
                      in.

  --dry-run           Print the planned actions (which directory the
                      plist would land in and the `launchctl bootstrap`
                      target) without writing files or invoking
                      launchctl.
```

BEHAVIOR:

- The embedded `com.agent-harbor.server.plist` body is identical for
  both modes — only the destination directory and the `launchctl
bootstrap` target differ. The plist's `ProgramArguments` invoke
  `/usr/local/bin/ah server start`, so the installed unit drives the
  SC2 unified-server entry point.
- The plist sets `RunAtLoad=true` + `KeepAlive=true` with
  `ThrottleInterval=10s` so launchd restarts the process on crash but
  throttles tight crash loops.
- Linux installations use the systemd units shipped under
  `packaging/linux/`; `ah server install` is currently a macOS-only
  helper.

#### ah enroll

```text
ah enroll [GLOBAL OPTIONS] <SUBCOMMAND>

DESCRIPTION
  Management of the per-host enrollment-daemon's enrollment registry.

  NOTE: You do not need `ah enroll` to use your own machine with Agent Harbor.
  Signing in with `ah login` enrolls this host automatically for as long as the
  daemon runs, and `ah daemon autostart enable` is the whole of the "keep it
  enrolled across reboots" decision (Executor-Enrollment.md §2.4). `ah enroll`
  is for the cases automatic enrollment deliberately does not cover: a shared
  build machine or cloud VM administered on someone else's behalf, a host
  enrolled with a server nobody is interactively signed in to, an air-gapped
  deployment, or a machine whose enrollment must outlive any user session.

  All mutating subcommands write
  `$STATE/agent-harbor/enrollment-daemon/enrollments.toml` atomically
  and signal the running daemon over its control socket so it
  hot-reloads its connection pool. Reading subcommands (`list`,
  `status`) report the UNION of what the daemon answering the control
  socket reports and what the registry holds: after Fleet Connect M2
  that daemon owns the `operator` rows only, while the per-user daemon
  owns the `auto` rows, so a row it does not report is rendered from
  disk (carrying the recorded `last-error`) rather than omitted.

GLOBAL OPTIONS
  --state-dir <PATH>         Override the state-directory root for this
                             invocation (default: the
                             `enrollment.state-dir` config key, else
                             $XDG_STATE_HOME-derived).
  --control-socket <PATH>    Override the daemon's control-socket path
                             (default: $XDG_RUNTIME_DIR-derived).

SUBCOMMANDS
  install --remote-server <URL>
          [--name <ID>]
          [--identity-provider spiffe|files|vault|exec]
          [--identity-spiffe-socket <PATH>]
          [--identity-cert <PATH> --identity-key <PATH>]
          [--default]
                       Add or update an enrollment row. Idempotent keyed by
                       --name (defaults to the URL host).

                       Running `install` against a server that already has an
                       automatic (`source=auto`) row PROMOTES that row to
                       `source=operator` in place, keeping its existing SVID,
                       so the enrollment stops being daemon-managed.

  list                 Print one row per enrollment with state, remote-server,
                       and source (`auto` = daemon-managed, created by
                       `ah login`; `operator` = created by `ah enroll install`).
  status [<NAME>]      Detailed status for one or all enrollments, including
                       the reason an automatic enrollment is not connected
                       (offline, expired login, permission denied).
  share --team <ID>    Widen an owner-scoped automatic enrollment so the named
                       team's sessions may be placed on this machine.
  pause <NAME>         Pause an enrollment — keep config, disconnect.
  resume <NAME>        Resume a paused enrollment.
  set-default <NAME>   Mark which enrollment local sessions use by default.
  uninstall <NAME>     Remove the enrollment AND wipe its identity material
                       under `$STATE/agent-harbor/enrollment-daemon/<NAME>/`.
  reload               Force the daemon to re-read enrollments.toml now.

  daemon enable        Enable + start the OS service unit (systemd/launchd/SCM).
  daemon disable       Stop + disable the OS service unit.
  daemon status        Print whether the daemon is running.
  daemon restart       Force a restart (rare; reload covers most cases).
```

BEHAVIOR:

- `install` writes to `enrollments.toml` (atomic temp + rename, mode 0640
  owned by the calling user). After the write, it pokes the daemon's
  control socket with a `reload` verb; if no daemon is running the install
  still succeeds — the next `ah enroll daemon enable` will pick the entry
  up at startup.
- `uninstall` removes the entry from the TOML and recursively deletes
  the per-enrollment subdirectory so a future `install` with the same
  name cannot inherit a stale SVID.
- See `Executor-Enrollment.md` §2.3 for the full semantics and the
  underlying control-socket protocol.

#### ah executor enroll

> **Deprecated since M9.** Prefer `ah enroll install` for declarative
> management and `ah server enrollment-agent` for the long-running
> daemon. The legacy alias prints a deprecation note to stderr and
> forwards the equivalent install side effect (writes to
> `enrollments.toml` + signals the running daemon to reload). The
> parser is preserved so existing integrations continue to work.

```text
ah executor enroll [OPTIONS]

DESCRIPTION
  Enroll an executor machine with an Agent Harbor server. The executor
  stays connected and ready to receive tasks.

OPTIONS (choose identity via --identity; SPIFFE is default)
  --remote-server <URL>          Server URL (default: from config)
  --rest-api <yes|no>            Enable the REST API (default: no)
  --bind <ADDRESS>               Bind address for the REST API (default: 0.0.0.0)
  --port <P>                     Port to listen on
  --db <URL|PATH>                Database URL or path
  --labels <KEY=VALUE>...        Labels for executor (e.g., region=us-west, gpu=true)
  --resources <JSON>             Resource capabilities as JSON object
  --resources-file <PATH>        Resource capabilities from a JSON/YAML file
  --tags <TAG>...                Tags for grouping executors
  --name <NAME>                  Friendly name for this executor
  --heartbeat-interval <SEC>     Heartbeat interval in seconds (default: 30)
  --max-concurrent-tasks <N>     Maximum concurrent tasks (default: auto-detect)
  --ssh <enabled|disabled>       Enable or disable SSH tunnel target (default: enabled)
  --ssh-dst <HOST:PORT>          Allowed tunnel destination for OpenTcp (default: 127.0.0.1:22)

  --identity <spiffe|files|vault|exec|insecure>  Identity provider (default: spiffe)
  --spiffe-socket <PATH>         SPIFFE Workload API socket path (default: /run/spire/sockets/agent.sock)
  --expected-server-id <SPIFFE>  Expected SPIFFE ID of the access point (e.g., spiffe://example.org/ah/serve)
  --spiffe-mode <x509|jwt>       SPIFFE SVID type to request (default: x509)

  --cert-file <PATH>             [files] Client certificate (PEM)
  --key-file <PATH>              [files] Client private key (PEM)
  --ca-file <PATH>               [files] CA bundle (PEM)
  --server-san <LIST>            [files|vault|exec] Peer verification policy: comma‑sep items like dns=ap.example.com,uri=spiffe://example.org/ah/serve,pin=<sha256>

  --vault-addr <URL>             [vault] Vault address
  --vault-role <ROLE>            [vault] Role name (AppRole/JWT auth implied by env/config)
  --vault-path <PATH>            [vault] Issue path (default: pki/issue/<role>)

  --dynamic-cert-cmd <CMD>       [exec] Command that prints PEM materials on stdout
  --dynamic-cert-ttl <DURATION>  [exec] Refresh interval (e.g., 30m)

DEV‑ONLY
  --identity insecure            Dev: insecure mode (no peer verification). Not allowed in release builds unless explicitly enabled.
```

BEHAVIOR:

- Exactly one `--identity` mode is active. If omitted, `spiffe` is assumed.
- SPIFFE mode: the agent obtains and auto‑rotates its X.509 SVID from the [SPIFFE Workload API](https://spiffe.io/docs/latest/spiffe-about/overview/); file‑based mTLS flags are invalid.
- Files/Vault/Exec modes: `--server-san` is required to define peer verification policy (SAN allowlist and optional SPKI pinning). When using Vault, certificates are issued from the [Vault PKI secrets engine](https://developer.hashicorp.com/vault/docs/secrets/pki); exec mode can wrap custom brokers.
- Insecure mode: for development only; refused unless explicitly permitted by build/config.
- `--ssh` defaults to `enabled`; when `disabled`, CONNECT/OpenTcp to this executor is refused.
- `--ssh-dst` specifies the exact destination enforced by the agent for `OpenTcp` (default `127.0.0.1:22`).

When `--rest-api yes` and `--bind/--port` are set, the daemon also serves the REST API documented in [REST-Service/API.md](REST-Service/API.md). This is the same code path used by `ah server`, so enabling it effectively turns the enrolling executor into a valid `remote-server` for `ah task` clients.

ACP TRANSPORT OPTIONS (access-point path):

- `--acp-uds <PATH>`: Enable ACP over Unix domain socket at PATH (defaults to platform-specific standard location).
- `--acp-ws <yes|no>`: Enable ACP over WebSocket at `/acp/v1/connect` (default: yes).
- All ACP transports share identical JSON-RPC framing; enabling multiple transports is supported concurrently.

#### ah agent get-task — Provisional

```text
ah agent get-task [OPTIONS]

DESCRIPTION
  Print the current task prompt for agents. With --autopush, configure VCS hooks to push after each commit. Auto-discovers the repository root and supports multi-repo scenarios.

OPTIONS
  --autopush              Configure VCS hooks for automatic pushing
  --agent <TYPE>          Agent kind (for prompt inspection context)
  --model <MODEL>         Model kind (for prompt inspection context)
  --repo <PATH>           Repository path
```

Status: documented for agent-only task context retrieval, but not implemented as `ah agent get-task` in the current CLI. Related user-facing surface: `ah task get`; setup environment extraction is exposed through task-oriented compatibility behavior rather than this agent namespace.

#### ah agent get-setup-env — Provisional

```text
ah agent get-setup-env [OPTIONS]

DESCRIPTION
  Extract and print environment variables from @agents-setup directives across initial and follow-up tasks. Supports VAR=value and VAR+=value syntax, merges multi-task values, and outputs KEY=VALUE per line. Auto-discovers repos in multi-repo layouts and prefixes output per repo. Requires being on an agent branch with a valid task file.

OPTIONS
  --repo <PATH>           Repository path
```

Status: documented for agent-only setup-env extraction, but not implemented as an `ah agent` subcommand in the current CLI.

#### ah agent command — agent-invoked in-session commands

`ah agent command <subcommand>` groups commands that an **agent invokes during its own
session** (distinct from operator/launcher commands such as `ah agent start`). Each command
assumes an active session context and resolves the current session id and executor from the
environment the agent runs in. It is the home for agent-driven session-control verbs.

##### ah agent command switch-os

```text
ah agent command switch-os <OS> [OPTIONS]

DESCRIPTION
  Migrate the current session's leader execution to a freshly provisioned executor of the
  target OS, carrying the recorded history and version-controlled working-tree state, and
  continue the session there. The local agent instance exits once the server confirms the
  handoff. See Session-Leadership-Migration.md.

ARGS
  <OS>                     Target operating system: linux | macos | windows

OPTIONS
  --executor <EXECUTOR_ID> Pin the migration to a specific target executor machine instead of
                           letting the server provision/select one.
```

Behavior (see [Session-Leadership-Migration.md](Session-Leadership-Migration.md) for the full
flow): flush AHR to the server and block until acknowledged (capturing the fenced
content-addressed snapshot) → request the switch → on server confirmation, exit the local
agent → the server provisions/selects the target executor and **launches a fresh agent to
continue the session** through the [Session](Session-Lifecycle.md) continuation path. There is
one path; `--executor` pins a machine, otherwise the server selects/provisions one (preferring
a host that already holds the fenced snapshot, e.g. a synced fleet follower's host). The
working-tree materialization is content-addressed: content the target already holds is a cache
hit and is not transferred, and anything fetched is verified against its hash — so a target
that was a synced follower needs little or no transfer. Non-version-controlled files are not
migrated.

Status: provisional; the orchestration is new, but it composes existing primitives (durable
leases, the AHR append/ack pipeline, the VCS workspace-delta transfer, and session resume).

##### ah agent command message

```text
ah agent command message <RECIPIENT> --message <TEXT> [OPTIONS]
ah agent command message <RECIPIENT> --message-file <FILE> [OPTIONS]

DESCRIPTION
  Send a message from the current agent session to another agent — typically one that has
  access to a resource this session lacks (a different OS, particular hardware, a live
  deployment, or a subsystem it owns) — or, subject to policy, to a person in the
  organization. It is the canonical way an agent sends such a message (the agent is
  instructed via its prompt to run this command; program-writing modes use the SDK
  equivalent — there is no bespoke function-call tool).
  Agent recipients receive an attributed participant ([from: <this> (agent)]); human
  recipients are reached via Notification Routing. See Cross-Agent-Messaging.md.

ARGS
  <RECIPIENT>              A recipient descriptor resolved through the directory:
                            - capability   (e.g. `os=windows`, `hardware=fpga`)
                            - responsibility label (e.g. `staging-deploy`, `payments-subsystem`)
                            - `role:<org-role>` (e.g. `role:product-owner`) for a person
                            - a session id or ah user id
                          Only recipients the policy permits are addressable.

OPTIONS
  --message <TEXT>         Message body (or --message-file <FILE>; reads stdin if neither given).
  --await                 Park the current session until the recipient replies; the reply
                          resumes it as an attributed participant.
  --category <CAT>        The org-context request category this message falls under (e.g.
                          `product.decision`, `publication.approve`); governs policy/approval.
  --advisory              Force the recipient's approval queue instead of direct delivery;
                          the default follows the sender→recipient edge policy.
```

Behavior: resolves the current session from the environment, resolves `<RECIPIENT>` through the
directory (task [session DAG](WebUI-PRD.md), executor capability advertisement, org-context
roles, or explicit id), enforces the policy + per-session message budget / loop caps, and
dispatches on the resolved path — an agent recipient's delivery endpoint with `from: { kind:
"agent", session: <this_session> }` (resuming/starting it), or a human recipient via
Notification Routing. When the edge is advisory (or `--advisory`/a human recipient), the message
enters the recipient's approval queue instead (see
[Cross-Agent-Messaging.md](Cross-Agent-Messaging.md#policy-and-governance) and
[Session-Sharing.md](Session-Sharing.md#moderated-driving-suggest-and-approve)).

#### ah agent sandbox

```text
ah agent sandbox [OPTIONS] -- <CMD> [ARGS...]

DESCRIPTION
  Launch a process inside the configured sandbox profile (Linux namespaces/seccomp; macOS Seatbelt). Useful for testing.

OPTIONS
  --type <local|devcontainer|vm>    Sandbox profile (default: local)
  --allow-egress <yes|no>           Override default egress policy (default: no)
  --allow-ingress <PORT[/PROTO]>    Allow inbound tunnels on specific ports (repeatable)
  --allow-containers <yes|no>       Permit launching nested containers (default: yes)
  --allow-vms <yes|no>              Permit nested virtualization inside the sandbox
                                    (default: yes)
  --allow-kvm <yes|no>              Expose /dev/kvm (implies --allow-vms)
                                    (default: yes on Linux hosts where /dev/kvm exists)
  --mount-rw <PATH>...              Persistent carve-out: direct host R/W; writes survive teardown
  --mount-ro <PATH>...              Extra read-only mounts
  --overlay <PATH>...               Overlay-backed cache: host reads pass through; writes are session-local and discarded at teardown
  --blacklist <PATH>...             Always denied: reads and writes both fail with access-denied
  --env <KEY=VALUE>...              Inject environment variables (policy filtered)
  --timeout <DURATION>              Auto-terminate sandbox after wall-clock timeout
  --fs-snapshots <auto|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-winfsp|agentharborfs-interpose|agentharborfs-fskit|git|disable>
                                    Filesystem snapshot provider (default: auto)
  --overlay-materialization <lazy|eager>
                                    When to copy files from base layer to AgentHarborFS overlay (default: lazy)
  --agentharborfs-socket <PATH>           Use an existing AgentHarborFS daemon socket
```

BEHAVIOR:

The `ah agent sandbox` command provides a seamless workflow for launching a process (e.g. a shell) within a sandboxed environment with automatic filesystem snapshot management.

**Filesystem Detection and Snapshot Strategy:**

- **Repository Selection**: Selects the working directory through the standard [Repository Selection](CLI-Repository-Selection.md) logic.
- **FS Snapshots Provider Selection**: Applies the standard [FS Snapshot Provider Selection](CLI-FS-Snapshot-Provider-Selection.md) algorithm with the repository root to select a provider.

3. **Pre-Sandbox Snapshot Creation**: Before entering the sandbox, creates filesystem snapshots/clones to preserve the current workspace state.

**Sandbox Entry and TUI Launch:**

4. **Sandbox Environment Setup**: Launches the process within the configured sandbox profile:
   - **Namespace isolation**: User, mount, PID, UTS, IPC, and time namespaces
   - **Filesystem controls**: Bind mounts the pre-created snapshots, applies read-only sealing, and sets up overlay filesystems
   - **Network isolation**: Loopback-only by default with optional slirp4netns integration
   - **Resource limits**: Cgroups v2 controls for memory, CPU, PID limits
   - **Device access**: Controlled access to `/dev/fuse`, `/dev/kvm` based on flags

5. **TUI Dashboard Launch**: Within the sandboxed environment, automatically launches the TUI dashboard ([TUI-PRD.md](TUI-PRD.md)) with:
   - **Auto-multiplexer attach**: Detects and attaches to tmux/zellij/screen sessions
   - **Project/Branch/Agent selectors**: Pre-populated with repository and agent information
   - **Integrated workflow**: Task creation and monitoring within the isolated environment
   - **Filesystem isolation**: All operations work within the snapshotted workspace

**Integration Points:**

- **FS Snapshots**: Leverages the `ah-fs-snapshots-daemon` for sudo-less privileged operations
- **Sandbox Core**: Uses Linux sandboxing implementation from [Local-Sandboxing-on-Linux.status.md](Sandboxing/Local-Sandboxing-on-Linux.status.md)
- **TUI Dashboard**: Provides the interactive interface described in [TUI-PRD.md](TUI-PRD.md)
- **Security Model**: Maximum isolation by default with explicit opt-in for additional capabilities

This command enables safe experimentation with agent workflows while preserving the host filesystem state through automatic snapshot management.

**Filesystem Path Classes:**

`--mount-rw`, `--overlay`, and `--blacklist` compile into a per-session AgentHarborFS path-policy tree that classifies every filesystem access into one of six classes from [Local-Sandboxing-on-Windows.md §5.2](Sandboxing/Local-Sandboxing-on-Windows.md) (the semantics generalise unchanged to Linux and macOS):

| Class                     | Source                                                                                                                                         | Read                           | Write                                | Persists past teardown |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------ | ------------------------------------ | ---------------------- |
| **Workspace**             | the cwd / repo root                                                                                                                            | yes (CoW)                      | yes (CoW upper)                      | no — discarded         |
| **Overlay-backed cache**  | `--overlay <PATH>` + per-platform defaults (Cargo, npm, pip, Yarn, Maven, Gradle, …)                                                           | yes (host data passes through) | yes, but goes to session upper layer | no — discarded         |
| **Read-only passthrough** | any path NOT covered by another class, when default-outside-policy = `read-only`                                                               | yes (host data)                | denied                               | n/a                    |
| **Persistent carve-out**  | `--mount-rw <PATH>`                                                                                                                            | yes (host)                     | yes (host)                           | **yes**                |
| **Blacklisted**           | `--blacklist <PATH>` + per-platform sensitive defaults (`~/.ssh`, `~/.gnupg`, `~/.aws`, gcloud, `~/.kube`, `~/.netrc`, `~/.password-store`, …) | denied                         | denied                               | n/a                    |
| **Default-deny**          | when default-outside-policy = `deny`                                                                                                           | denied                         | denied                               | n/a                    |

Per-platform cache and sensitive-path defaults are emitted by `ah-sandbox::PathPolicyBuilder` (`crates/ah-sandbox/src/path_policy_builder.rs`). The policy is recorded on the AgentHarborFS branch at session prep and consulted by every VFS access; on Windows the sandbox additionally installs a per-process device map (`NtSetInformationProcess(ProcessDeviceMap)`) that redirects every drive letter mentioned by a classified path into the branch root, so the child sees its CWD at the original host path while all I/O routes through the overlay. See [AgentHarborFS-Per-process-FS-mounts.md](AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md).

Example:

```sh
# Workspace defaults to cwd; here we additionally:
#   - overlay `~/.cargo` as session-discarded cache
#   - carve out a persistent build-output dir on D:
#   - deny access to a sensitive secrets dir even though it's under home
ah agent sandbox \
  --fs-snapshots agentharborfs \
  --overlay ~/.cargo \
  --mount-rw D:/persistent-build-out \
  --blacklist ~/Documents/secrets \
  -- bash -c "cargo build && cp -r \"\${CARGO_TARGET_DIR:-target}\"/release/* /d/persistent-build-out/"
```

TODO: Verify that these align with everything described in [Sandbox-Profiles.md](Sandbox-Profiles.md)

See also: Local-Sandboxing-on-Linux.md for detailed semantics.

#### ah agent inject-into-parent — **Provisional**

> **Status: provisional / unverified.** This command exists in the
> spec only. The injection mechanisms it relies on (`ptrace`
> syscall interpose, `LD_PRELOAD` re-exec, PATH-wrap shim) and the
> per-provider permission posture (Codex Cloud / Jules / GitHub
> Coding Agent / Claude.ai Code / Cursor) have not been validated
> end-to-end against any real provider sandbox. Operators MUST
> NOT depend on it for production observability of managed-agent
> sessions until at least one per-provider PoC succeeds; see
> [Managed-Agent-Sandbox-Executor.md §10](Managed-Agent-Sandbox-Executor.md#10-feasibility-caveat--poc-required-per-provider)
> for the per-provider feasibility matrix and PoC requirements.
> The command is documented here so the spec surface stays
> coherent with the rest of `ah agent`; the implementation is
> gated behind the `--experimental-features managed-sandbox`
> global flag until a green PoC lands, after which the gate is
> removed and the provisional status is lifted.

```text
ah agent inject-into-parent --task <TASK_ID>
                            [--no-mitm-proxy]
                            [--llm-api-only]
                            [--config <PATH>]
                            [--quiet | --verbose]

DESCRIPTION
  Hot-attaches AH command-trace + LLM MITM-proxy instrumentation
  to the calling process's PARENT (the running agent process
  resolved via getppid()) and arranges for that instrumentation
  to outlive this command's exit. Oneshot: the persistent state
  lives in the attached parent, not in this CLI.

  Intended ONLY for invocation by agent processes running inside
  a managed-agent sandbox (Class 3 executor; Codex Cloud / Jules
  / GitHub Coding Agent / Claude.ai Code / Cursor hosted agents).
  Humans operating the CLI directly should not invoke this — for
  observing agent runs the user controls themselves, use
  `ah agent start` instead.

  The command reads ~/.config/agent-harbor/managed-sandbox.toml
  (provisioned via the persistent-environment setup snippet in
  Managed-Agent-Sandbox-Executor.md §6), posts to the server's
  POST /api/v1/executors/sandbox-attach endpoint, starts an
  in-process MITM proxy on a random loopback port, sets
  HTTPS_PROXY in the parent's environment, hot-attaches the
  interpose layer via the strongest available mechanism in the
  fallback chain, and exits 0 with the instrumentation live in
  the parent.

OPTIONS
  --task <TASK_ID>          The managed-sandbox session's task id;
                            the AH preamble in the user's prompt
                            supplies $AH_TASK_ID. Required.
  --no-mitm-proxy           Skip the MITM proxy stage; record
                            only shell-level command traces. Use
                            when the per-provider PoC has shown
                            the agent's HTTPS client does not
                            honor HTTPS_PROXY.
  --llm-api-only            Skip the shell-level interpose;
                            record only LLM API calls via the
                            MITM proxy. Use when the sandbox
                            denies ptrace and LD_PRELOAD but
                            permits HTTPS_PROXY.
  --config <PATH>           Override the default config-file
                            location (~/.config/agent-harbor/
                            managed-sandbox.toml).
  --quiet, --verbose        Logging level.

EXIT STATUS
  0   Instrumentation attached; recording is live in the parent.
  1   Generic failure (config missing, attach-token rejected,
      parent process not found, etc.). Detail on stderr.
  2   injection_blocked: no mechanism in the fallback chain
      worked. The preamble policy MUST instruct the agent to
      STOP rather than proceed with no recording on this exit.
```

The companion provisional commands `ah managed-sandbox install-ca`
(trust the AH MITM CA into the sandbox's system trust store at
Stage A) and `ah managed-sandbox probe` (validate that the
attach-token + injection-mechanism chain works before the agent
ever runs) live under their own subcommand group; the same
provisional gate (`--experimental-features managed-sandbox`)
applies. Per-stage usage in
[Managed-Agent-Sandbox-Executor.md §§3, 6](Managed-Agent-Sandbox-Executor.md#3-lifecycle);
implementation notes in
[Managed-Agent-Sandbox-Executor.md §8](Managed-Agent-Sandbox-Executor.md#8-implementation-surface).

#### ah agent start

```text
ah agent start [OPTIONS]

DESCRIPTION
  Start an agent by preparing an isolated working copy, configuring sandboxing, and launching the agent with the provided prompt. Used by the TUI and REST server for task execution.

OPTIONS
  --agent <TYPE>[@VERSION]      Agent type and optional version to use
  --prompt <TEXT>               Prompt text to pass to the agent (required with --non-interactive)
  --from-snapshot <SNAPSHOT_ID> Snapshot to restore before starting
  --output-format <text|basic-text|json|stream-json>
                                 Output format and TUI style (default: text).
                                 See [Output-Modes.md](Output-Modes.md) for the full
                                 definition of each value. Specifying the global --json
                                 flag implies --output-format=json.
  --non-interactive             Agent executes a single turn and exits (default: false).
                                 See [Output-Modes.md](Output-Modes.md). Equivalent to
                                 `codex exec`, `claude -p`, `cursor-agent -p`, etc. The
                                 global --non-interactive flag also enables this.
  --agent-ui-style <native|ah>  Output schema (default: native). See [Output-Modes.md](Output-Modes.md).
                                 Aliases for "ah": "agent-harbor", "agent harbor"
                                 (case insensitive).
  --strict-output-spec          Fail if the agent does not natively support the
                                 requested output config (default: warn + fall back).
  --llm-api <ALIAS|URL>         LLM API endpoint: a URL, a [[llm-provider]]
                                 preset name, or a built-in alias (see below)
  --llm-api-key <KEY>           API key for custom LLM API
  --llm-api-proxy-url <URL>     LLM API proxy URL
  --acp-agent-cmd <CMD>         When --agent acp: command to launch an ACP agent (env: AH_ACP_AGENT_CMD)
  --repo <PATH>                 Repository path (auto-detected if omitted)
  --working-copy <auto|cow-overlay|worktree|in-place>
                                 Working copy mode for isolation (default: auto)
  --fs-snapshots <auto|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-winfsp|agentharborfs-interpose|agentharborfs-fskit|git|disable>
                                 Filesystem snapshot provider (default: auto)
  --sandbox <local|devcontainer|vm|disabled>
                                 Sandbox profile to use (default: local)
  --devcontainer <PATH|TAG>     Devcontainer path or image/tag
  --allow-egress <yes|no>       Allow network egress from sandbox (default: no)
  --allow-containers <yes|no>   Permit nested containers (default: yes)
  --allow-vms <yes|no>          Permit nested virtualization (default: yes)
  --allow-web-search            Allow web search capabilities for supported agents
  --model <MODEL>               Model to use for the agent (overridable per agent)
  --codex-model <MODEL>         Model for Codex agent (default: gpt-5-codex)
  --claude-model <MODEL>        Model for Claude agent (default: sonnet)
  --env <KEY=VALUE>...          Additional environment variables for agent
  --timeout <DURATION>          Maximum execution time before auto-termination
  --output-dir <PATH>           Directory for recordings and artifacts
  --follow                      Monitor execution and emit notifications on completion
  --mcp-config <PATH>           Path to MCP configuration file (JSON format, see MCP Configuration section)
```

BEHAVIOR:

The `ah agent start` command orchestrates the complete agent execution workflow, integrating filesystem isolation, sandboxing, and agent launching. This is the core execution command used by the TUI's agent pane and by the REST server for task execution.

**Working Copy Setup:**

- **Repository Selection**: Selects the working directory through the standard [Repository Selection](CLI-Repository-Selection.md) logic.
- **FS Snapshots Provider Selection**: Applies the standard [FS Snapshot Provider Selection](CLI-FS-Snapshot-Provider-Selection.md) algorithm with the repository root to select a provider.

3. **Workspace Preparation**: Creates an isolated working copy according to `--working-copy` mode:
   - `cow-overlay`: Copy-on-write overlay preserving original repo paths
   - `worktree`: Isolated directory with bind mounts for path preservation
   - `in-place`: Direct execution on current working copy (no isolation)
   - `auto`: Selects optimal mode for the chosen provider

**Snapshot Restoration:**

- **From Snapshot**: When `--from-snapshot` is specified, the workspace is restored from the given filesystem snapshot, enabling fast task launches by skipping expensive checkout and build operations
- **Incremental Builds**: Restored snapshots provide primed build caches and incremental build state for significantly faster agent startup

**Sandbox Environment Setup:**

4. **Sandbox Profile Selection**: Configures the execution environment based on `--sandbox`:
   - `local`: Process sandbox with namespaces and resource limits (Linux: namespaces + seccomp; macOS: Seatbelt profiles)
   - `devcontainer`: Launches inside a Docker/Podman devcontainer with full container-based isolation. See **Devcontainer Sandbox** below.
   - `vm`: Executes in lightweight virtual machine
   - `disabled`: Direct host execution (policy-gated)

5. **Sandbox Configuration**: Applies sandbox-specific settings:
   - Network isolation with optional egress via `--allow-egress`
   - Nested container/VM permissions via `--allow-containers`/`--allow-vms`
   - Resource limits and device access controls
   - Environment variable injection via `--env`

**Devcontainer Sandbox (`--sandbox devcontainer`):**

When `--sandbox-type devcontainer` is specified together with `--sandbox`,
the agent execution follows a container-based isolation path. As of SC10
(see [Project-VM-Recipes.md §"In-container bootstrap"](Project-VM-Recipes.md#in-container-bootstrap)),
the default path is **unified** with the VM-sandbox path: both substrates
route through the host server's `POST /api/v1/vm-sessions/launch`
endpoint, which mints a BI1 bootstrap payload (JWT + enrollment details),
base64-encodes it into `AH_BOOTSTRAP_PAYLOAD_BASE64`, and starts the
container with that env var set. The in-container `bootstrap-from-carrier`
reads the env var, seeds the enrollment registry, dials the host's fleet
QUIC port, and runs the agent under `PassthroughRecorder` with AHR
uploads streaming back to the host (SC8). The launch token `devcontainer`
appears alongside `tart`, `lima`, and `qemu` on the
`POST /api/v1/vm-sessions/launch` request body's `vm_orchestrator` field.

SC22 D4: the SC10 escape-hatch `AH_DEVCONTAINER_LEGACY_REST_HOP=1`
(which re-enabled the pre-SC10 dual-REST-hop path) and its helper
codepath have been removed. All devcontainer dispatches now run through
the unified vm-sessions/launch pipeline described above.

Requirements:

- Docker or Podman must be installed and accessible on the host.
- The `ah` binary must be available inside the container (typically via
  image or volume mount). Project images built via `ah vm build` against
  `.ah/devcontainer-recipe.toml` already include `ah`.

Starting point support: The `--starting-point` and `--from-snapshot` flags are forwarded to the container's REST API, where the container-local starting point provider resolves them independently. The unified path additionally accepts the Layer-4 starting-point images produced by `ah vm starting-point` (SC11) via the `--from-image` field on the launch request.

Layered image names (SC11):

- `agent-harbor-nix-base` — Layer-2: Nix + dev shell.
- `agent-harbor-agents-base` — Layer-2.5: Layer-2 + Codex, Claude, Gemini,
  Cursor CLIs.
- `ah-linux-<distro>-agent-harbor` — Layer-3: project-specific overlay.
- `ah-linux-<distro>-agent-harbor:startingpoint-<sha>` — Layer-4: per-
  commit starting point (output of `ah vm starting-point`).

See also: [Nix-Devcontainer/Devcontainer-Design.md §"Layered Images"](Nix-Devcontainer/Devcontainer-Design.md#layered-images)
for image construction; [SC8-In-VM-Recording.md](SC8-In-VM-Recording.md)
for the in-container AHR upload path.

Example:

```bash
# Start Claude in a devcontainer sandbox
ah agent start --agent claude --sandbox --sandbox-type devcontainer \
  --prompt "Implement the REST API endpoint"

# With a specific starting point
ah agent start --agent codex --sandbox --sandbox-type devcontainer \
  --starting-point clean --prompt "Fix the failing tests"
```

**VM Sandbox (`--sandbox-type vm`):**

When `--sandbox-type vm` is specified together with `--sandbox`, the agent execution follows a virtual-machine-based isolation path. This provides stronger isolation than containers by running the agent inside a full Linux VM managed by a hypervisor.

Additional CLI flags for VM sandbox mode:

- `--vm-orchestrator <auto|tart|lima|qemu|hyperv|virtualbox|aws-ec2|gcp-compute|azure-vm|oci-compute|hetzner-cloud|digitalocean|ovh-cloud|openstack|kube-pod|kubevirt|nomad-job>`: Select the VM backend (default: `auto`). Auto-detection on macOS prefers Tart for macOS guests (per [Dev-VM-Sessions.md](Dev-VM-Sessions.md)) and Lima for Linux guests; on Linux it tries QEMU, on Windows Hyper-V. Cloud backends (SC13) require their respective credentials in environment variables: `aws-ec2` needs `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_REGION` (or `~/.aws/credentials` / IMDSv2 IAM role); `gcp-compute` needs `GOOGLE_CLOUD_PROJECT` + `GCP_ZONE` (and either Application Default Credentials or `GOOGLE_APPLICATION_CREDENTIALS`); `azure-vm` needs `AZURE_SUBSCRIPTION_ID` + `AZURE_RESOURCE_GROUP` + `AZURE_LOCATION` + `AZURE_ACCESS_TOKEN`; `hetzner-cloud` needs `HCLOUD_TOKEN` + `HCLOUD_LOCATION`; `digitalocean` needs `DIGITALOCEAN_TOKEN` + `DO_REGION`; `oci-compute` needs `OCI_TENANCY_OCID` + `OCI_COMPARTMENT_OCID` + `OCI_REGION`; `ovh-cloud` needs `OVH_APPLICATION_KEY` + `OVH_APPLICATION_SECRET` + `OVH_CONSUMER_KEY` + `OVH_PROJECT_ID` + `OVH_REGION`; `openstack` needs `OS_AUTH_URL` + `OS_PROJECT_NAME` + `OS_USERNAME` + `OS_PASSWORD` + `OS_REGION_NAME`. Cluster backends (SC14) read: `kube-pod` and `kubevirt` need `KUBE_API_SERVER` (or in-cluster `KUBERNETES_SERVICE_HOST`) + `KUBE_NAMESPACE` (default `default`) + `KUBE_TOKEN`; `nomad-job` needs `NOMAD_ADDR` (default `http://127.0.0.1:4646`) + optional `NOMAD_TOKEN` + `NOMAD_DC` (default `dc1`) + `NOMAD_DRIVER` (`docker`/`qemu`/`raw_exec`; default `docker`). The `kube-pod` backend ships the SC10-style devcontainer-in-cluster Pod path; `kubevirt` posts a true `VirtualMachineInstance` under `apis/kubevirt.io/v1` and is the one needed for trace-recording workloads. See [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) and [Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md) for the full credential discovery contract and per-cloud image lookup.
- `--vm-guest-os <auto|macos|linux>`: Guest operating system to target (default: `auto`). On macOS hosts `auto` resolves to `macos` (so Tart wins under `--vm-orchestrator auto`); elsewhere it resolves to `linux`. Set explicitly to bias auto-detection or to select Tart's `tart-linux-arm` variant over the `tart-macos` variant.
- `--vm-name <NAME>`: Use a specific existing VM instead of creating a temporary one. When omitted, a temporary VM is created and cleaned up after execution.

Execution flow:

1. **Select VM orchestrator**: Detects or creates the orchestrator backend based on `--vm-orchestrator` and `--vm-guest-os`. Currently supported: Tart (macOS host; macOS or Linux-ARM guest) and Lima (macOS host; Linux guests). Coming soon: QEMU/KVM (Linux), Hyper-V (Windows), VirtualBox (cross-platform).

2. **Get or create VM**: If `--vm-name` is specified, uses the named VM (starting it if stopped). Otherwise, creates a temporary VM from the default image and starts it.

3. **Bootstrap REST access point**: Starts `ah webui --host 0.0.0.0 --port 9080` inside the VM as a background daemon. Polls the health endpoint (`/api/v1/healthz`) until the server is ready, then optionally runs `ah health --self-test` for installation verification. Access is either direct (via the VM's routable IP) or tunneled (via SSH local-port-forward).

4. **Create task via REST API**: Sends a task creation request to the VM's REST API (`POST /api/v1/tasks`) with the agent type, model, prompt, starting point, and interactive mode. The VM's internal `StartingPointProvider` and `FsSnapshotProvider` handle workspace management.

5. **Stream output**: Polls the VM's REST API for task status until a terminal state is reached (completed, failed, or cancelled). Status updates are emitted according to the `--output-format` setting.

6. **Cleanup**: If a temporary VM was created, it is stopped and deleted after execution. Named VMs are left running.

Requirements:

- A VM orchestrator must be installed (e.g., Lima via `brew install lima` on macOS)
- The `ah` binary must be installed inside the VM (via provisioning or pre-built image)

Starting point support: The `--starting-point` and `--from-snapshot` flags are forwarded to the VM's REST API, where the VM-local starting point provider resolves them independently.

Example:

```bash
# Start Claude in a VM sandbox (auto-detect orchestrator)
ah agent start --agent claude --sandbox --sandbox-type vm \
  --prompt "Implement the REST API endpoint"

# Use a specific existing VM
ah agent start --agent codex --sandbox --sandbox-type vm \
  --vm-name my-dev-vm --prompt "Fix the failing tests"

# Specify Lima orchestrator explicitly
ah agent start --agent claude --sandbox --sandbox-type vm \
  --vm-orchestrator lima --prompt "Add authentication"

# With a starting point inside the VM
ah agent start --agent codex --sandbox --sandbox-type vm \
  --starting-point clean --prompt "Run the test suite"
```

**Agent Execution:**

6. **Agent Launch**: Executes the specified agent type with the provided prompt:
   - **ACP client**: When `--agent acp` is selected, Agent Harbor wraps an external ACP-compliant binary. Launch command resolution: `--acp-agent-cmd` → `AH_ACP_AGENT_CMD` → PATH search for `acp-agent`/`mock-agent` (fallback `acp-agent`). Provide subcommand-style invocations directly, e.g., `--acp-agent-cmd "opencode acp"` or `--acp-agent-cmd "mock-agent --scenario foo.yaml"`. Environment forwarded: `ACP_LLM_API`, `ACP_LLM_API_KEY`, `ACP_INITIAL_PROMPT`, `ACP_OUTPUT=json` (when `--output json*`), `ACP_SNAPSHOT_CMD`.
   - **Interactive Mode**: When `--non-interactive` is not specified, launches agent in interactive mode. The `--prompt` parameter is optional and allows pre-seeding the agent's initial context.
   - **Non-Interactive Mode**: When `--non-interactive` is specified, launches agent in non-interactive mode (e.g., `codex exec`). The `--prompt` parameter is required in this mode.
   - **Output Formatting**: Output is controlled by two separate knobs:
     - `--output-format`: Controls both TUI style and serialization format
       - `text`: Full animated TUI with live updates (default)
       - `basic-text`: Non-animated line-by-line output, suitable for scripting
       - `json`: Single JSON object emitted at completion
       - `stream-json`: Newline-delimited JSON events streamed in real-time
     - `--agent-ui-style`: Controls the agent UI style
       - `native`: Use agent's native TUI and output schema (default)
       - `ah`: Use Agent Harbor's unified TUI and schema. Aliases: "agent-harbor", "agent harbor".
         When combined with agents that support ACP (via `acp_stdio_launch_command`), this enables the
         Agent Activity TUI for structured display of thoughts, tool calls, and file edits.
     - `--strict-output-spec`: When set, fail if the agent doesn't support the requested output configuration instead of falling back to a supported format. Different agents have varying levels of output format support - see each agent's integration notes for details.
   - Local agents: Launches directly in the prepared sandbox environment
   - Cloud agents: May use browser automation when `--browser-automation true`
   - Session recording: Captures output with `ah agent record` when `--record-output yes`

**LLM API Proxy Routing:**

When `--llm-api-proxy-url` is specified, the agent uses an LLM API proxy for request routing instead of direct API calls:

- **Session Preparation**: Automatically prepares a routing session with the proxy using either a user-provided or randomly generated API key
- **Credential Discovery**: For random keys, discovers credentials from environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`) or common credential files (`.codex/auth.json`, `.config/claude/auth.json`)
- **Provider Mapping**: Maps agent types to appropriate providers:
  - `codex` → OpenAI provider
  - `claude` → Anthropic provider
  - Other agents → OpenRouter fallback
- **Request Routing**: All LLM API calls are routed through the proxy with the prepared session configuration
- **Session Management**: Sessions automatically expire after 3 days of inactivity or can be explicitly ended

**Environment Variables (VM / devcontainer launch — SC6–SC10):**

When `--sandbox vm` or `--sandbox devcontainer` is in effect, the
launcher honours the following env vars to override defaults that the
host server otherwise resolves from its in-process fleet inventory:

- `AH_VM_SESSION_LAUNCH_URL` — REST endpoint the launcher posts to.
  When unset, uses the local loopback `ah server start`. SC6 sets this
  to the Tart bridge IP so the in-VM daemon can dial back to the host's
  fleet QUIC port.
- `AH_FLEET_URL` — Fleet QUIC URL the in-VM daemon dials back to. When
  unset, the server-side fallback co-locates the fleet port with REST.
  Required when `AH_VM_SESSION_LAUNCH_URL` points at a non-loopback
  host (consolidated `ah server start` splits REST and fleet UDP onto
  separate ports).
- `AH_VM_SESSION_TENANT_ID` — Tenant ID stamped onto the JWT minted by
  the launch handler. Defaults to the local fleet tenant
  (`00000000-0000-0000-0000-000000000000`). Override when the fleet
  inventory expects a different tenant.
- `AH_VM_SESSION_PROJECT_ID` — Project ID stamped onto the JWT.
- `AH_VM_SESSION_GUEST_CWD` — Guest/container working directory for
  `ExecuteAgent` dispatch and session metadata. When unset,
  devcontainer launches use the image `WORKDIR` if available; VM
  launches leave `cwd` unset so the guest uses its provisioned default.
- `AH_INSECURE_TLS=1` — Bypass TLS verification when dialing the
  host's REST and fleet listeners. Only honoured by SC8 demos against
  the dev REST server; never set this in production.
- `AH_BOOTSTRAP_PAYLOAD_BASE64` — (SC10 carrier) Base64-encoded JSON
  payload the in-container `bootstrap-from-carrier` reads to seed
  the enrollment registry. Set automatically by the unified
  devcontainer launcher; documented for diagnostic reproduction.

**MCP Configuration (Model Context Protocol):**

Agent Harbor supports extending agents with external tools and capabilities through the Model Context Protocol (MCP). MCP servers can be configured via command-line flags or JSON configuration files, enabling agents to interact with external services, databases, APIs, and custom tools.

**Configuration Methods:**

**JSON Configuration File** (`--mcp-config <PATH>`):

- Load MCP server definitions from a JSON file
- Path supports tilde expansion (e.g., `~/.config/mcp-servers.json`)

**MCP Configuration File Format:**

The JSON configuration file should contain a `mcpServers` object where each key is a server name and the value is the server configuration:

```json
{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": {
        "GITHUB_TOKEN": "${GITHUB_TOKEN}"
      }
    },
    "weather-api": {
      "url": "https://mcp.example.com/weather",
      "headers": {
        "Authorization": "Bearer ${WEATHER_API_KEY}"
      },
      "timeout": 30000
    }
  }
}
```

**Transport Types:**

MCP servers support three transport mechanisms:

1. **STDIO Transport** (local process communication):
   - Fields: `command` (required), `args` (optional), `env` (optional)
   - Use for Node.js servers, Docker containers, local binaries
   - Example: `{"command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"]}`

2. **HTTP Transport** (HTTP-based communication):
   - Fields: `url` (required), `headers` (optional), `timeout` (optional)
   - Use for remote REST API servers
   - Example: `{"url": "http://localhost:8080", "timeout": 60000}`

3. **SSE Transport** (Server-Sent Events streaming):
   - Fields: `url` (required), `headers` (optional), `timeout` (optional)
   - Use for real-time event streaming servers
   - Example: `{"url": "https://mcp.example.com/events"}`

**Common Configuration Fields:**

- `name`: Server identifier
- `transport_type`: One of `stdio`, `http`, or `sse` (auto-detected from fields present)
- `command`: Executable command (STDIO only)
- `args`: Command arguments array (STDIO only)
- `url`: Server URL (HTTP/SSE only)
- `env`: Environment variables object (STDIO only, supports `${VAR_NAME}` resolution)
- `headers`: HTTP headers object (HTTP/SSE only, supports `${VAR_NAME}` resolution)
- `timeout`: Request timeout in milliseconds (HTTP/SSE only)
- `enabled_tools`: Array of tool names to enable (allowlist)
- `disabled_tools`: Array of tool names to disable (denylist)
- `tools`: Tool configuration (agent-specific, see below)

**Environment Variable Resolution:**

Agent Harbor resolves environment variable references in the `${VAR_NAME}` format:

- **Supported Fields**: `env` object values, `headers` object values
- **Resolution**: Variables are resolved from the agent's environment before launch
- **Use Case**: Safely pass secrets without writing them to disk
- **Example**: `"GITHUB_TOKEN": "${GITHUB_TOKEN}"` resolves to the actual token value

**Agent-Specific MCP Configuration:**

Each agent type has unique MCP configuration requirements and behaviors:

**1. Claude Code Agent:**

- **Configuration Method**: Writes `mcp-config.json` to agent's home directory
- **CLI Flag**: `--mcp-config <path>`
- **Transport Support**: All (stdio, http, sse)
- **Tool Filtering**: Supports `enabled_tools` and `disabled_tools`
- **Special Behavior**: None
- **Example**:
  ```bash
  ah agent start --agent claude --mcp-config ~/.config/mcp-servers.json
  ```

**2. Codex Agent:**

- **Configuration Method**: Generates TOML config in isolated `.codex` directory
- **Config Location**: `<agent_home>/.codex/config.toml`
- **Environment**: Sets `CODEX_CONFIG_DIR` to isolated config directory
- **Transport Support**: STDIO and HTTP (SSE treated as HTTP)
- **TOML Format**: Uses `[mcp_servers.<name>]` sections
- **Environment Variables**: Listed in `env_vars` array (STDIO), values from process environment
- **Authentication**: HTTP servers use `bearer_token_env_var` for tokens
- **Tool Filtering**: Supports `enabled_tools`, `disabled_tools`, and `tool_timeout_sec`
- **Special Features**: Automatically enables `rmcp_client` feature flag
- **TOML Example**:
  ```toml
  [mcp_servers.github]
  command = "npx"
  args = ["-y", "@modelcontextprotocol/server-github"]
  env_vars = ["GITHUB_TOKEN"]
  tool_timeout_sec = 30
  enabled_tools = ["create_issue", "list_repos"]
  ```

**3. Gemini Agent:**

- **Configuration Method**: Appends to existing `~/.gemini/settings.json`
- **CLI Flag**: `--allowed-mcp-server-names <comma-separated>`
- **Transport Support**: All (stdio, http, sse)
- **HTTP Field Mapping**: Uses `httpUrl` instead of `url` for HTTP transport
- **Selective Activation**: Only newly added servers are activated via `--allowed-mcp-server-names`
- **Tool Filtering**: Supports tool filtering via configuration
- **Special Behavior**: Preserves existing settings, appends new servers
- **Example**:
  ```bash
  ah agent start --agent gemini --mcp-config ~/.config/mcp-servers.json
  # Internally translates to: gemini --allowed-mcp-server-names github,weather-api
  ```

**4. GitHub Copilot CLI Agent:**

- **Configuration Method**: Writes `mcp-config.json` to agent's home directory
- **CLI Flag**: `--additional-mcp-config @<path>` (note the `@` prefix requirement)
- **Transport Support**: All (stdio, http, sse)
- **Tool Filtering**: Automatically defaults `tools` to `["*"]` (all tools) if not specified
- **Special Behavior**: Requires `@` prefix for file paths, aggressive tool defaulting
- **Example**:
  ```bash
  ah agent start --agent copilot --mcp-config ~/.config/mcp-servers.json
  # Internally translates to: copilot --additional-mcp-config @/path/to/mcp-config.json
  ```

**Security Considerations:**

- **Environment Variables**: Never hardcode secrets in configuration files; use `${VAR_NAME}` references
- **File Permissions**: Ensure MCP configuration files have appropriate permissions (e.g., `chmod 600`)
- **Network Isolation**: Consider sandbox `--allow-egress` settings when using HTTP/SSE MCP servers
- **Credential Rotation**: Regularly rotate tokens and API keys referenced in configurations

**Error Handling:**

- Missing environment variables in `${VAR_NAME}` references result in clear error messages
- Invalid transport configurations (e.g., missing required fields) are caught during validation
- MCP server connectivity failures are logged with diagnostic information
- Agent-specific configuration errors reference the relevant documentation

For detailed agent-specific MCP configuration patterns and troubleshooting, see:

- Claude Code: `specs/Public/3rd-Party-Agents/Claude-Code.md`
- Codex: `specs/Public/3rd-Party-Agents/Codex.md`
- Gemini CLI: `specs/Public/3rd-Party-Agents/Gemini-CLI.md`
- GitHub Copilot CLI: `specs/Public/3rd-Party-Agents/GitHub-Copilot-CLI.md`

7. **Monitoring and Completion**: Tracks agent execution and handles completion:
   - Real-time event streaming for TUI integration
   - OS notifications on completion when `--follow` is specified
   - Automatic cleanup of workspaces and sandbox resources

**Integration Points:**

- **FS Snapshots**: Leverages the `ah-fs-snapshots-daemon` for sudo-less privileged operations
- **REST Server**: Used for task execution with `--from-snapshot` for fast launches from cached snapshots
- **TUI Agent Pane**: This command runs inside the right pane of multiplexer windows created by the TUI dashboard (usually wrapped in a `ah agent record` invocation)
- **Time Travel**: Creates FsSnapshots at logical boundaries for later inspection and branching; `--from-snapshot` enables fast restoration for SessionBranching
- **Multi-OS Fleets**: Supports execution on leader and follower machines in coordinated fleets

**Error Handling:**

- Validates that `--prompt` is provided when `--non-interactive` is specified
- Validates snapshot existence when `--from-snapshot` is specified
- Ensures provider and sandbox compatibility
- Provides clear error messages for configuration conflicts
- Graceful cleanup of workspaces and sandbox resources

**Examples:**

```bash
# Start agent with custom prompt
ah agent start --agent claude --prompt "Implement a REST API for user management"

# Fast launch from cached snapshot (REST server workflow)
ah agent start --from-snapshot repo@commit-abc123 --agent codex --non-interactive

# Execute with specific agent and devcontainer sandbox
ah agent start --agent claude --sandbox --sandbox-type devcontainer --prompt "Add authentication to the API"

# Run in-place without isolation (policy-gated)
ah agent start --working-copy in-place --sandbox disabled --agent openhands --prompt "Fix the bug in the login function"

# Use LLM API proxy with automatic credential discovery
ah agent start --agent codex --llm-api-proxy-url http://localhost:18081 --prompt "Implement a new feature"

# Use LLM API proxy with explicit API key
ah agent start --agent claude --llm-api-proxy-url http://localhost:18081 --llm-api-key sk-custom-key-123 --prompt "Review the code changes"
```

#### ah agent models

```text
ah agent models [--agent <TYPE>] [--output-format <text|json>] [--acp-agent-cmd <CMD>]

DESCRIPTION
  List models for an agent from the built-in agent catalog or, when available,
  a short ACP probe. Defaults to `--agent claude`.

OPTIONS
  --agent <TYPE>              Agent software to list models for.
  --output-format <text|json> Output format (default: text).
  --acp-agent-cmd <CMD>       External ACP launch command used when `--agent acp`
                              or when overriding the catalog ACP command.

BEHAVIOR
  For catalog-backed agents, the command prints deterministic model metadata
  without requiring a live agent login. For Grok Build, `ah agent models
  --agent grok` returns the catalog models `grok-build` (default) and
  `grok-composer-2.5-fast`.

  The listing is NOT authoritative for account entitlement. Determinism and
  working without a live login are the point of the catalog, and the ACP probe
  reports what the ACP adapter advertises — neither is a query against the
  vendor backend for the credential in use. Consequently:

    - A listed model may be unavailable to the account actually in use.
    - An unlisted model may be perfectly valid and is NOT rejected: `--model`
      is passed through to the agent verbatim, and the agent (or its vendor
      backend) is the authority on whether it resolves.

  Treat the output as a discovery aid, not an allow-list. To confirm what a
  given credential can reach, consult the agent's own account-scoped model
  listing.
```

#### ah agent workspace prepare

> **Removed — use [`ah branch create`](#ah-branch).**

`ah agent workspace prepare` has been superseded by the provider-agnostic
[`ah branch create`](#ah-branch), which offers every capability the old command
did (provider selection, working-copy mode, `--cwd`, `--task-id`, `--json`, and
the `exec_path` + `cleanup_token` output contract). All former callers — task
managers, and the daemon's `PrepareWorkspace` control-plane RPC — migrate to
`ah branch create`.

Migration mapping (the JSON output contract is unchanged except for an added
`branch_id`, so scripts keep working after swapping the command name):

| Old (`ah agent workspace prepare …`)                                               | New (`ah branch create …`)        |
| ---------------------------------------------------------------------------------- | --------------------------------- |
| `ah agent workspace prepare`                                                       | `ah branch create`                |
| `--json`                                                                           | `--json`                          |
| `--fs-snapshots <P>`                                                               | `--fs-snapshots <P>`              |
| `--working-copy <M>`                                                               | `--working-copy <M>`              |
| `--cwd <PATH>`                                                                     | `--cwd <PATH>`                    |
| `--task-id <ID>`                                                                   | `--task-id <ID>`                  |
| output `exec_path` / `working_copy` / `provider` / `cleanup_token` / `task_branch` | same fields, **plus** `branch_id` |

Two behavioral upgrades come with the move: `ah branch create` records a durable
resource-intent obligation **before** it allocates the workspace (so an
interrupted prepare cannot leak — see
[Task-Resource-Management.md](Task-Resource-Management.md)), and it runs the
`[branch]` pre/post-create lifecycle hooks (see
[Configuration → `[branch]`](Configuration.md#branch-section)).

See also: [FS-Snapshots-Overview](FS-Snapshots/FS-Snapshots-Overview.md) for
provider directory layouts and cleanup-token semantics.

#### ah agent instructions — Provisional

```text
ah agent instructions [OPTIONS] [SOURCE-FILE]

DESCRIPTION
  Process a dynamic agent instruction file into the final prompt text, expanding workflow commands (see Workflows.md) and consuming `@agents-setup` directives without printing them.

OPTIONS
  --output <FILE>                 Write processed prompt to FILE (default: stdout)
  --json                          Emit JSON { prompt, diagnostics:[], env:{} }
  --print-diagnostics <yes|no>    Also print diagnostics to stderr (default: yes)
  --cwd <PATH>                    Resolve workflows relative to PATH (default: repo root)

ARGUMENTS
  SOURCE-FILE                     Dynamic instruction file path (default: .agents/dynamic-instructions.md)
```

Behavior:

- Reads the `SOURCE-FILE`, expands lines beginning with `/` using the resolution rules in [Workflows.md](Workflows.md).
- During processing, `@agents-setup` lines set environment variables for the session but are not included in the output prompt text.
- Search path for workflow commands prepends `.agents/workflows` (if present) to the system `PATH`, so any executable in `PATH` is valid; `.agents/workflows` has highest priority.
- If no executable for `/name` is found, include fallback contents of `.agents/workflows/name.txt` when present.
- Prints the final prompt to stdout by default or writes to `--output`.

JSON output and exit codes:

- `--json` emits `{ prompt: <string>, diagnostics: [<string>...], env: { KEY: VALUE } }`.
- Non‑zero exit on I/O errors; workflow command failures are reported in diagnostics but do not abort unless the executable is missing and no `.txt` fallback exists.

Notes:

- Useful for manual testing and editor shebang usage. Example shebang: `#!/usr/bin/env ah agent instructions`.
- Linking per‑agent instruction file paths is handled by `ah repo instructions link`.
- Status: spec-only in the current CLI. Repo instruction creation/linking is also provisional until the `ah repo instructions` command group is implemented.

#### ah agent starting-cloud-task — Provisional

```text
ah agent starting-cloud-task [OPTIONS]

DESCRIPTION
  Record a task description and optionally create a new branch. On an existing agent branch, append as a follow-up task; otherwise requires --branch-name to create a new agent branch. Used by cloud agents at task start.

OPTIONS
  --task-description <DESC>   Record the given task description
  --branch-name <NAME>        Name to use for the task description file
```

Status: documented for cloud-agent bootstrap, but not implemented in the current CLI.

#### ah agent network get-keys — Provisional

```text
ah agent network get-keys [OPTIONS]

DESCRIPTION
  Request session connectivity credentials.

OPTIONS
  --provider <netbird|tailscale|auto>   Connectivity provider
  --tag <name>                          Tag for the connection
```

Status: documented for session connectivity diagnostics, but not implemented in the current CLI.

#### ah agent relay tail — Provisional

```text
ah agent relay tail --session <ID> --host <NAME> [OPTIONS]

DESCRIPTION
  Relay utilities (fallback).

OPTIONS
  --session <ID>                 Session identifier (required)
  --host <NAME>                  Host name (required)
  --stream <stdout|stderr|status>
                                 Stream to tail (default: stdout)
```

#### ah agent relay send — Provisional

```text
ah agent relay send --session <ID> --host <NAME> --control <JSON>

DESCRIPTION
  Send relay control payloads (fallback).
```

Status: relay tail/send are documented fallback diagnostics, but not implemented in the current CLI.

#### ah agent fs status

```text
ah agent fs status [OPTIONS]

DESCRIPTION
  Run filesystem detection and report capabilities, provider selection, and mount point information for the current working directory or specified path.

OPTIONS
  --path <PATH>         Path to analyze (default: current working directory)
  --json                Emit machine-readable JSON output
  --verbose             Include detailed capability information
  --detect-only         Only perform detection without provider selection

ARGUMENTS
  PATH                  Optional path to analyze filesystem capabilities
```

Behavior:

- **Repository Selection**: Selects the working directory through the standard [Repository Selection](CLI-Repository-Selection.md) logic.
- **FS Snapshots Provider Selection**: Applies the standard [FS Snapshot Provider Selection](CLI-FS-Snapshot-Provider-Selection.md) algorithm with the repository root to select a provider.
- **Mount Point Info**: Displays mount point details, dataset names, and filesystem-specific metadata
- **Provider Specific Details**: Each provider can contribute additional details to the output.
- **JSON Output**: When --json is specified, provides structured output for programmatic use including provider scores and capability flags

JSON output schema (example):

```json
{
  "path": "/home/user/work/project",
  "provider": "zfs",
  "mount_point": "/pool/dataset",
  "capabilities": {
    "cow": true
  }
  "provider_data": {
    "dataset": "pool/dataset"
  }
}
```

Implementation notes:

- MUST call `ah_fs_snapshots::provider_for(path)` for provider detection and capability scoring.
- Errors MUST be descriptive (e.g., invalid path, permission denied); `--json` mode emits `{ "error": "..." }` with non‑zero exit.

Examples:

```bash
ah agent fs status --json
ah agent fs status --path . --verbose
```

Exit codes:

- 0 success; non‑zero on detection errors (invalid path, permissions) or internal errors.

```
ah agent fs init-session [OPTIONS]
```

The `init-session` command was present in earlier versions of the CLI, but it was removed.
All remaining references to it in the code or elsewhere in this spec should be removed.

#### ah agent followers accept-connections

```text
ah agent followers accept-connections --session <ID> [OPTIONS]

DESCRIPTION
  Initiate and wait for follower acknowledgements; prints per-host status.

OPTIONS
  --hosts <list>            List of hosts to handshake with
  --timeout <sec>           Timeout in seconds
```

#### ah agent followers list

```text
ah agent followers list

DESCRIPTION
  List configured follower hosts and tags (diagnostics; same data as GET /api/v1/followers when in REST mode).
```

#### ah agent followers sync-fence

```text
ah agent followers sync-fence [OPTIONS]

DESCRIPTION
  Perform a synchronization fence ensuring followers match the leader snapshot before execution; emits per-host status.

OPTIONS
  --timeout <sec>             Timeout in seconds
  --tag <k=v>                 Tag filter
  --host <name>               Host filter
  --all                       Apply to all followers
```

#### ah agent followers run

```text
ah agent followers run [OPTIONS] [--] <COMMAND> [ARGS...]

DESCRIPTION
  Run a command on selected followers (multi‑OS fleet execution).

OPTIONS
  --tag <k=v>                 Tag filter
  --host <name>               Host filter
  --all                       Apply to all followers

ARGUMENTS
  COMMAND                     Command to run on followers
  ARGS                        Arguments for the command
```

Execution model:

- These `ah agent` subcommands execute on the leader for the session and fan out to followers over SSH (via HTTP CONNECT, with optional client‑side relay in hybrid fleets). The REST service never connects to followers; it only receives events for observability.
- For remote sessions, prefer: `ssh <leader> -- ah agent ...` so execution remains leader‑local.

#### ah agent record

```text
ah agent record [OPTIONS] [--] <COMMAND> [ARGS...]
ah agent record export <SESSION_ID> --include-snapshot <none|slim|full> --out <FILE> [--remote-server <URL>]
ah agent record import <FILE.ahr> [--remote-server <URL>]

DESCRIPTION
  Record terminal output of any command with byte-perfect fidelity. Captures PTY output, resize events, and timing for replay/analysis. Provides real-time snapshot detection for UI interaction. Used internally by `ah agent start` for session recording.

OPTIONS
  -o, --out-file <FILE>      Output .ahr file path (no file created if omitted)
  --rows <N>                 Terminal rows (attempts to resize; default: current size)
  --cols <N>                 Terminal columns (attempts to resize; default: current size)
  --brotli-q <0-11>          Brotli compression quality (default: 4)
  --gutter <left|right|none> Position of snapshot indicator gutter (default: left)
  --headless                 Run without live viewer UI
  --env <KEY=VALUE>          Environment variable to set (repeatable)
  --task-manager-socket <PATH> Path to task manager socket for event streaming/coordination

ARGUMENTS
  COMMAND                    Command to execute and record
  ARGS                       Arguments for the command
```

`record export` and `record import` are compatibility subcommands recognized
before launching the historical `record <COMMAND>` path. A command literally
named `export` or `import` should be invoked through a wrapper or absolute path
to avoid that reserved-word dispatch.

Snapshot-carrying export modes:

- `--include-snapshot=none` preserves the default non-snapshot export behavior.
- `--include-snapshot=slim` writes AgentHarborFS `SNAPSHOT_MANIFEST`,
  `SNAPSHOT_BLOB`, and `SNAPSHOT_INDEX` AHR records for the selected/latest
  session AgentHarborFS branch or snapshot. Slim mode carries only VCS-tracked dirty
  or modified blobs after `.gitignore` and generated/cache exclusions
  (`target/`, `node_modules/`, `.cache/`, `__pycache__/`, etc.). The manifest
  still exposes omitted paths; reads of omitted blobs after import report a
  fetch-needed/offline error if the source host is unavailable.
- `--include-snapshot=full` writes the same manifest/blob/index record types,
  but carries every file and symlink blob referenced by the manifest, including
  generated or default-excluded paths such as `target/` and `node_modules/`.
  Full exports are self-contained for offline import and write blob records
  incrementally as they are fetched so the exporter does not collect the entire
  workspace payload in memory before writing.

`record import` uploads an AHR to the local/remote daemon and returns the
read-only AgentHarborFS import mount path. Snapshot-carrying imports consult the
embedded `SNAPSHOT_INDEX` to load carried blobs by hash and expose index
evidence through imported branch status.

BEHAVIOR:

- **Terminal Resizing**: When `--rows` and `--cols` are specified, attempts to resize the current terminal window using xterm-compatible Window Ops escape sequences. This works on most modern terminals but may be disabled in some configurations or unsupported on certain terminal multiplexers.
- **Output File**: When `--out-file` is not specified, no recording file is created. The command still runs and displays output normally, but no .ahr file is saved.
- **IPC Integration**: Always starts an IPC server for external snapshot notifications from filesystem snapshot commands, enabling real-time UI interaction and task creation from snapshots even when no output file is saved.
- **Task Manager Socket**: When `--task-manager-socket` is specified, the recorder connects to this socket to stream events back to the task manager for real-time UI updates and coordination. The socket path follows OS-specific conventions:
  - Linux: `$XDG_RUNTIME_DIR/ah/task-manager.sock` (or `/tmp/ah/task-manager.sock` if `XDG_RUNTIME_DIR` is not set)
  - macOS: `$TMPDIR/ah/task-manager.sock` (or `/tmp/ah/task-manager.sock` if `TMPDIR` is not set)
  - Other Unix systems: `/tmp/ah/task-manager.sock`
- **Recorder IPC Socket**: For communication with `ah agent fs snapshot` commands, a temporary IPC socket is created in a temporary directory with the name `recorder.sock` and exposed via the `AH_RECORDER_IPC_SOCKET` environment variable.

#### ah show-sandbox-execution

```text
ah show-sandbox-execution <COMMAND> [--id <EXECUTION_ID>] [--session <SESSION_ID|AHR>]
                          [--session-socket <PATH>] [--follow]

DESCRIPTION
 Attach to a running recorder session socket and stream output (PTY + piped stdout/stderr) for a single execution. Replays backlog first, then follows live output. Keystrokes are forwarded back to the underlying PTY so you can answer prompts (e.g., sudo). Intended for IDE/TUI follower panes and ACP `terminal/create` follower flows.

OPTIONS

- `--id <EXECUTION_ID>`: Optional execution identifier for telemetry and downstream correlation.
- `--session <SESSION_ID|AHR>`: Optional session identifier (or .ahr path when replaying offline) for telemetry/UX hints.
- `--session-socket <PATH>`: Path to the Unix domain session socket exposed by `ah agent record --passthrough --session-socket ...`. When omitted, falls back to `AH_CMDTRACE_SESSION_SOCKET` (required for live attach).

ARGUMENTS

- `COMMAND`: Original command string being followed (display only; does not spawn a new process).
```

NOTES

- The tool expects an already running recorder session socket; it does not start or manage the recorded command. Use `ah agent record --passthrough --session-socket …` or the ACP gateway’s standard `terminal/create` follower request (which carries the socket path) to obtain it.
- The follower prints terminal output verbatim (UTF-8) and ignores resize hints unless a session socket provides them. If the socket closes, the follower exits after flushing any remaining backlog.

#### ah agent follow-cloud-task

```text
ah agent follow-cloud-task [OPTIONS] <TASK_ID>

DESCRIPTION
  Monitor cloud agent execution by translating live browser output to terminal display. Enables TUI monitoring of cloud agents.

OPTIONS
  --browser-profile <NAME>    Browser profile for monitoring
  --refresh-interval <SEC>    Output refresh interval (default: 5)
  --output-format <text|json> Output format for monitoring data

ARGUMENTS
  TASK_ID                     Cloud task ID to monitor
```

#### ah agent follow-remote-task — Provisional

```text
ah agent follow-remote-task [OPTIONS] <TASK_ID>

DESCRIPTION
  Monitor remote task execution by connecting to server SSE events and translating them into terminal output.

OPTIONS
  --remote-server <NAME|URL>   Remote server to connect to (uses configured server if not specified)
  --output-format <text|json>  Output format for monitoring data (default: text)
  --retry-interval <SEC>       Interval between reconnection attempts (default: 5)

ARGUMENTS
  TASK_ID                      Remote task ID to monitor
```

Status: spec-only in the current CLI. Use REST-backed task/session monitoring commands or `ah agent follow-cloud-task` for the implemented cloud-browser monitor.

#### ah agent ask-expert

```text
ah agent ask-expert [OPTIONS]

DESCRIPTION
  Submit a research brief via stdin to an AI chat service and return expert
  feedback on stdout. Used by the research agent in Long-Horizon Task Execution
  workflows when the implementation agent is stuck and needs external help.

  The command reads the research brief from stdin, submits it to the specified
  AI service using browser automation, and outputs the response to stdout. This
  enables pipeline integration with other tools.

  Supported chat services:
  - chatgpt: OpenAI ChatGPT (default)
  - claude: Anthropic Claude
  - gemini: Google Gemini
  - grok: X.AI Grok

OPTIONS
  --service <SERVICE>         Chat service to query (chatgpt, claude, gemini, grok)
                              Overrides AGENT_RESEARCH_SERVICE env var and config file.
                              Default: chatgpt
  --browser-profile <NAME>    Browser profile for authentication
                              Overrides AGENT_RESEARCH_PROFILE/AGENT_BROWSER_PROFILE
                              env vars and config file.
  --timeout <SECONDS>         Response timeout in seconds
                              Overrides AGENT_RESEARCH_TIMEOUT env var and config file.
                              Default: 300
  --stream                    Stream response tokens as they arrive to stderr
                              while still outputting complete response to stdout.
                              Overrides AGENT_RESEARCH_STREAM env var and config file.
  --deep-research             Enable deep research mode. The chat service performs
                              more thorough research with multi-step web searches
                              before responding. Supported by ChatGPT and Gemini.
                              Note: Takes significantly longer than normal queries.
                              Overrides AGENT_RESEARCH_DEEP_RESEARCH env var
                              and config file.

ARGUMENTS
  None. Research brief is read from stdin.

EXAMPLES
  # Submit research brief and capture response
  echo "How do I implement OAuth2 PKCE flow in Rust?" | ah agent ask-expert --service chatgpt > response.txt

  # Use with specific browser profile
  cat research-brief.md | ah agent ask-expert --browser-profile research-agent --service gemini

  # Stream progress to stderr while capturing full response
  ah agent ask-expert --service claude --stream < brief.txt > answer.md

  # Use deep research mode for thorough multi-step web research
  echo "What are the latest AI developments?" | ah agent ask-expert --service chatgpt --deep-research

  # Use environment variables for defaults
  export AGENT_RESEARCH_SERVICE=claude
  export AGENT_RESEARCH_STREAM=true
  echo "..." | ah agent ask-expert

CONFIGURATION
  Default values can be configured in ah.toml or ~/.config/agent-harbor/config.toml:

  [research]
  service = "chatgpt"
  browser-profile = "research-agent"
  timeout = 300
  stream = false
  deep-research = false

  Configuration precedence (highest to lowest):
  1. CLI arguments
  2. Environment variables
  3. Configuration file
  4. Built-in defaults

ENVIRONMENT VARIABLES
  AGENT_RESEARCH_SERVICE            Default chat service (chatgpt, claude, gemini, grok)
  AGENT_RESEARCH_PROFILE            Browser profile name for authentication
  AGENT_BROWSER_PROFILE             Fallback browser profile if AGENT_RESEARCH_PROFILE
                                    is not set
  AGENT_RESEARCH_TIMEOUT            Request timeout in seconds
  AGENT_RESEARCH_STREAM             Enable streaming output ("true" or "false")
  AGENT_RESEARCH_DEEP_RESEARCH      Enable deep research mode ("true" or "false")

NOTES
  - Uses browser automation with an agent-owned browser profile (see browser
    profiles). On Linux, authentication errors can trigger one managed
    interactive-login reacquisition pass before the request fails. On macOS M8,
    the same recovery path now includes browser survey + best-effort session
    import, but not yet interactive login surfacing.
  - Browser automation always uses the Electron automation browser for request
    execution. Deprecated browser-executable CLI/config/env overrides are
    ignored.
  - Input is read from stdin until EOF
  - Output is written to stdout (use --stream to show progress on stderr)
  - Exit code 0 on success, non-zero on failure
  - Designed for programmatic integration with research workflows
  - Deep research mode is only supported by ChatGPT and Gemini
```

#### ah agent branch

> **`ah branch` vs `ah agent branch`.** [`ah branch`](#ah-branch) is the
> provider-agnostic, script-first surface for provisioning and managing branches
> across **any** snapshot provider (and, with `--remote-server`, on a server) —
> prefer it for task-manager/automation use and for non-AgentHarborFS providers.
> `ah agent branch` is the interactive, **AgentHarborFS-specific** convenience that
> _enters_ a branch shell by default and is tuned for hands-on local use. Both
> create branches through the same resource-intent ledger, both honor the
> `[branch]` lifecycle hooks, and both stack with `ah agent sandbox`.

```text
ah agent branch [SUBCOMMAND] [OPTIONS]

DESCRIPTION
  Interactive branch management for AgentHarborFS filesystem branches. Creates,
  enters, lists, and deletes branches. When invoked without a subcommand,
  opens an interactive fuzzy selector to choose and enter an existing branch.

  Branches provide isolated filesystem views (copy-on-write overlays) for
  agent coding sessions. They are stackable with `ah agent sandbox` — enter
  a branch first, then launch a sandbox inside the branch shell for full
  process + filesystem isolation.

SUBCOMMANDS
  create    Create a new branch and optionally enter it
  enter     Enter an existing branch (fuzzy select if no ID given)
  list      List active branches
  delete    Delete a branch and reclaim its storage

GLOBAL OPTIONS
  --mount <PATH>     AgentHarborFS mount point (default: $XDG_RUNTIME_DIR/agentharborfs)
```

##### ah agent branch create

```text
ah agent branch create [SNAPSHOT_ID] [OPTIONS]

DESCRIPTION
  Create a new AgentHarborFS branch, optionally from a specific snapshot. If no
  snapshot ID is given, the most recent snapshot is used. By default, enters
  the branch by spawning the user's $SHELL.

OPTIONS
  --name <NAME>              Human-readable name for the branch
  --command <CMD...>         Command to run inside the branch (default: $SHELL)
  --fs-snapshots <TYPE>      Filesystem snapshot provider override (for --dry-run)
  --dry-run                  Report what kind of snapshot would be created without
                             actually creating anything (provider, score, CoW support)
  --no-enter                 Create the branch but don't enter it

ARGUMENTS
  SNAPSHOT_ID                Snapshot ID to branch from (default: most recent)
```

Examples:

```bash
# Create a branch from the latest snapshot and enter it
ah agent branch create --name my-feature

# Dry-run: see which provider would be used
ah agent branch create --dry-run

# Create a branch without entering it
ah agent branch create --no-enter --name experiment
```

Exit codes:

- 0 success (or dry-run report); non-zero on creation errors or missing snapshots.

##### ah agent branch enter

```text
ah agent branch enter [BRANCH] [--] [COMMAND...]

DESCRIPTION
  Enter an existing AgentHarborFS branch. If no branch ID or name is given, opens
  an interactive fuzzy selector. Spawns $SHELL by default, or the specified
  command. Sets the AH_BRANCH_ID environment variable in the spawned process
  for integration with `ah agent sandbox`.

ARGUMENTS
  BRANCH                     Branch ID or name (opens fuzzy selector if omitted)
  COMMAND                    Command to run (default: $SHELL)
```

Examples:

```bash
# Interactive fuzzy-select a branch
ah agent branch enter

# Enter a specific branch by ID
ah agent branch enter 0000000000000042

# Enter a branch and run a specific command
ah agent branch enter my-feature -- bash -c "make test"
```

Exit codes:

- 0 success; non-zero on branch lookup failure or command exit code propagation.

##### ah agent branch list

```text
ah agent branch list [OPTIONS]

DESCRIPTION
  List all active AgentHarborFS branches.

OPTIONS
  --json                     Emit machine-readable JSON output
```

Examples:

```bash
ah agent branch list
ah agent branch list --json
```

Exit codes:

- 0 success; non-zero on communication errors with the AgentHarborFS daemon.

##### ah agent branch delete

```text
ah agent branch delete [BRANCH] [OPTIONS]

DESCRIPTION
  Delete an AgentHarborFS branch and reclaim its storage. If no branch ID or name
  is given, opens an interactive fuzzy selector. Prompts for confirmation
  unless --yes is given.

OPTIONS
  -f, --force                Force deletion even if branch has bound processes
  -y, --yes                  Skip confirmation prompt

ARGUMENTS
  BRANCH                     Branch ID or name (opens fuzzy selector if omitted)
```

Examples:

```bash
# Interactive deletion with confirmation
ah agent branch delete

# Force-delete a specific branch
ah agent branch delete my-feature --force --yes
```

Exit codes:

- 0 success; non-zero on deletion errors.

##### Stacking with ah agent sandbox

Branches and sandboxes are designed to be stackable. The recommended workflow is:

1. Enter a branch (provides filesystem isolation via CoW overlay):

   ```bash
   ah agent branch enter my-feature
   ```

2. Inside the branch shell, add process isolation:
   ```bash
   ah agent sandbox -- bash
   ```

The `ah agent branch enter` command sets the `AH_BRANCH_ID` environment variable. The `ah agent sandbox` command auto-detects this variable and reuses the branch, enabling seamless stacking without requiring the `--branch` flag explicitly.

- Filesystem (AgentHarborFS) snapshot/branch utilities:
  - `ah agent fs status [OPTIONS]` — Run filesystem detection and report capabilities, provider selection, and mount point information.
  - `ah agent fs snapshot [--recorder-socket <PATH>]` — Create a snapshot of the enclosing repository session.

#### ah agent fs snapshot

```text
ah agent fs snapshot [OPTIONS]

DESCRIPTION
  Create a filesystem snapshot at the current state using the detected snapshot provider. During agent recording sessions, coordinates snapshot creation with the recorder via IPC.

OPTIONS
  --recorder-socket <PATH>    IPC socket path for recorder notification (optional)
```

Behavior:

- **Repository Selection**: Uses standard [Repository Selection](CLI-Repository-Selection.md) logic
- **Provider Selection**: Applies [FS Snapshot Provider Selection](CLI-FS-Snapshot-Provider-Selection.md) algorithm
- **Snapshot Creation**: Creates filesystem snapshot using the selected provider
- **Recorder Coordination**: When --recorder-socket is provided, notifies the recorder process via Unix domain socket (TCP on Windows) using length-prefixed SSZ protocol before creating the snapshot

Implementation notes:

- When --recorder-socket is specified, MUST notify the recorder via length-prefixed SSZ protocol over Unix domain socket (TCP on Windows) before creating the snapshot
- Errors MUST be descriptive and include provider-specific error information

Examples:

```bash
# Create a snapshot with default settings
ah agent fs snapshot

# Create snapshot for recorder coordination during agent recording
ah agent fs snapshot --recorder-socket /tmp/recorder.sock
```

Exit codes:

- 0 success; non‑zero on snapshot creation errors, provider selection failures, or IPC communication errors.
  - `ah agent fs snapshots <SESSION_ID>` — List snapshots created in a particular agent coding session.
  - `ah agent fs branch create <SNAPSHOT_ID> [--name <NAME>]` — Create a writable branch from a snapshot.
  - `ah agent fs branch bind <BRANCH_ID>` — Bind the current (or specified) process to the branch view.
  - `ah agent fs branch exec <BRANCH_ID> -- <COMMAND> [ARGS...]` — Bind then exec a command within the branch context.

TODO: Use the consistent style used in the rest of the document when describing the commands above.

### 11) VM Management (`ah vm ...`)

VM management commands for listing and controlling virtual machines across
all available orchestrator backends (local: Tart, Lima, QEMU/KVM, Hyper-V;
cloud: AWS EC2, GCP Compute, Azure VM, OCI Compute, Hetzner Cloud,
DigitalOcean, OVH Public Cloud, OpenStack — per [SC13]) and
for driving the **project VM recipe** pipeline that produces Layer-3
project images.

The `ah vm` subcommand auto-detects available local orchestrators based
on the current platform. Cloud orchestrators are opt-in via the
`--orchestrator <cloud-id>` flag and require their respective credentials
in environment variables. Use `--orchestrator` to explicitly select a
backend. Recipe-driven commands (`build`, `rebuild`, `gc`, `promote`,
`inspect`, `shell`, `import`, `starting-point`) additionally honour
`--backend` to override which backend the recipe targets.

GLOBAL FLAGS (apply to every `ah vm` subcommand):

- `--orchestrator <auto|tart|lima|qemu|hyperv|aws-ec2|gcp-compute|azure-vm|oci-compute|hetzner-cloud|digitalocean|ovh-cloud|openstack>`: Select backend
  (default: `auto`). Cloud backends (SC13) construct from environment-
  variable credentials per the
  [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) credential discovery
  contract:
  - `aws-ec2`: `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_REGION`
    (or `~/.aws/credentials` profile per `AWS_PROFILE`, or EC2 IMDSv2
    IAM role).
  - `gcp-compute`: `GOOGLE_CLOUD_PROJECT` + `GCP_ZONE` (and ADC).
  - `azure-vm`: `AZURE_SUBSCRIPTION_ID` + `AZURE_RESOURCE_GROUP` +
    `AZURE_LOCATION` + `AZURE_ACCESS_TOKEN`.
  - `hetzner-cloud`: `HCLOUD_TOKEN` + `HCLOUD_LOCATION`.
  - `digitalocean`: `DIGITALOCEAN_TOKEN` + `DO_REGION`.
  - `oci-compute`: `OCI_TENANCY_OCID` + `OCI_COMPARTMENT_OCID` +
    `OCI_REGION`.
  - `ovh-cloud`: `OVH_APPLICATION_KEY` + `OVH_APPLICATION_SECRET` +
    `OVH_CONSUMER_KEY` + `OVH_PROJECT_ID` + `OVH_REGION`.
  - `openstack`: `OS_AUTH_URL` + `OS_PROJECT_NAME` + `OS_USERNAME` +
    `OS_PASSWORD` + `OS_REGION_NAME`.
- `--json`: Emit machine-readable JSON instead of a table.

[SC13]: AH-Server-Consolidation.plan.org

See also: [Project-VM-Recipes.md](Project-VM-Recipes.md),
[AH-Server-Consolidation.plan.org](AH-Server-Consolidation.plan.org),
[Session-Starting-Points.md](Session-Starting-Points.md),
[Cloud-VM-Adapters.md](Cloud-VM-Adapters.md),
[Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md).

#### ah vm list

```text
ah vm list [OPTIONS]

DESCRIPTION
  List all virtual machines across all available orchestrators (or a specific
  one selected via --orchestrator). Displays each VM's ID, name, state, and
  managing orchestrator.

OPTIONS
  --orchestrator <NAME>   Orchestrator backend (auto, lima, qemu, hyperv).
                          Default: auto (detect all available backends).
  --json                  Output results in JSON format instead of a table.
```

EXAMPLES:

```bash
# List all VMs across all orchestrators
ah vm list

# List VMs from Lima only
ah vm list --orchestrator lima

# List VMs in JSON format for scripting
ah vm list --json
```

#### ah vm start

```text
ah vm start <VM> [OPTIONS]

DESCRIPTION
  Start a stopped virtual machine. The VM is identified by name or ID.
  When multiple orchestrators are available, all are searched to find the VM.

ARGUMENTS
  <VM>                    Name or ID of the VM to start.

OPTIONS
  --orchestrator <NAME>   Restrict search to a specific orchestrator.
```

#### ah vm stop

```text
ah vm stop <VM> [OPTIONS]

DESCRIPTION
  Stop a running virtual machine. By default, a graceful ACPI shutdown is
  attempted. Use --force for immediate termination.

ARGUMENTS
  <VM>                    Name or ID of the VM to stop.

OPTIONS
  --orchestrator <NAME>   Restrict search to a specific orchestrator.
  --force                 Force-stop the VM (immediate poweroff).
```

#### ah vm delete

```text
ah vm delete <VM> [OPTIONS]

DESCRIPTION
  Delete a virtual machine and all its associated resources (disks, snapshots,
  configuration). By default, a running VM cannot be deleted; use --force to
  stop it first.

ARGUMENTS
  <VM>                    Name or ID of the VM to delete.

OPTIONS
  --orchestrator <NAME>   Restrict search to a specific orchestrator.
  --force                 Force-delete: stop a running VM before deleting.
```

#### ah vm snapshot

```text
ah vm snapshot create <VM> <NAME> [OPTIONS]
ah vm snapshot restore <VM> <NAME> [OPTIONS]
ah vm snapshot list <VM> [OPTIONS]
```

DESCRIPTION

Accepted VM snapshot commands. They provide cross-backend create, restore, and list operations using each orchestrator's closest snapshot primitive.

ARGUMENTS

- `VM`: VM name or ID.
- `NAME`: Snapshot label for `create` and `restore`.

OPTIONS

- `--orchestrator <NAME>`: Restrict operation to a specific orchestrator.
- `--json`: Emit machine-readable JSON for supported output paths.

#### ah vm build (SC4)

```text
ah vm build [OPTIONS]

DESCRIPTION
  Execute a project VM recipe (`.ah/vm-recipe.toml` or
  `.ah/devcontainer-recipe.toml`) and produce a Layer-3 image. When no
  `--recipe` is given the CLI walks up from the current working
  directory looking for an `.ah/` directory containing one. On Linux
  hosts that find BOTH a VM recipe and a devcontainer recipe at the
  same ancestor, the devcontainer recipe is preferred; on macOS, the
  VM recipe wins. Override either default with `--recipe PATH`.

OPTIONS
  --recipe <PATH>         Path to the recipe TOML file. Default:
                          discover by walking up from cwd.
  --backend <NAME>        Override the auto-selected backend
                          (`tart`, `lima`, `qemu`, `kubevirt`).
                          Auto-selection: `macos-*` family → `tart`;
                          `linux-*` family → `lima` (macOS host) or
                          `qemu` (Linux host).
  --tag <NAME>            Override the output image tag.
  --cache-from <IMAGE>    Seed the stage cache with another image's
                          results. Useful for warming cold builds in CI.
  --from-stage <NAME>     Bypass the cache for the named stage and
                          every stage after it. Earlier stages still
                          honour cached results. SC22 C1e: the driver
                          now computes a per-stage cache-key chain
                          (`sha256(recipe-meta + base-digest + chain
                          (stage_0..=N_keys))`) so a modification to
                          stage K only changes the K-th key and
                          beyond, leaving earlier keys stable. The
                          chain is surfaced via
                          `BuildOutcome::stage_cache_keys` so
                          `ah vm inspect` can render it; with
                          `--from-stage K --verbose` each stage logs
                          whether its key was treated as invalidated.
  --no-cache              Force every stage to re-run (bypass cache).
  --keep-on-failure       Leave the build VM around for debugging
                          when a stage fails.
  --auto                  Non-interactive: assume "yes" for all
                          prompts.

OUTPUT
  Prints either:
    "cache hit: image <name> (key <cache_key>)"            (full cache hit)
  or:
    "built image: <name> (key <cache_key>)" followed by    (cache miss)
    "  stage <name>: exit <code> in <ms> ms"   per stage
    "  stage <name>: skipped (only_if=false)"  for filtered stages
```

See [Project-VM-Recipes.md](Project-VM-Recipes.md) for the full recipe
file format, cache key composition, stage DSL (`only_if`), retention
policy, base lineage, and per-substrate behaviour.

#### ah vm rebuild (SC4)

```text
ah vm rebuild [RECIPE] [OPTIONS]

DESCRIPTION
  Convenience alias for `ah vm build --no-cache`. Re-builds the recipe
  from scratch, bypassing every cached stage. Useful when a base image
  has been rotated or when the recipe driver's content-addressed cache
  is corrupted.

ARGUMENTS
  RECIPE                  Optional recipe path (same default as
                          `ah vm build`).

OPTIONS
  --backend <NAME>        Override the auto-selected backend.
  --tag <NAME>            Override the output image tag.
```

#### ah vm gc (SC4)

```text
ah vm gc [OPTIONS]

DESCRIPTION
  Apply the recipe's retention policy to locally cached images. Walks
  every available orchestrator's image store, filters for entries that
  match the `ah-*` naming pattern, and deletes anything beyond the
  retention thresholds.

OPTIONS
  --keep <N>              Override the recipe's `keep_count`: retain
                          the N most recent images per family.
  --older-than <DUR>      Override the recipe's `keep_for`. Accepted
                          units: `s`, `m`, `h`, `d`, `w` (e.g. `30d`,
                          `12h`, `7w`). SC22 C1d: enforced via
                          `VmOrchestrator::image_created_at`. Backends
                          that don't expose per-image timestamps (every
                          backend except Tart + the mock today) emit a
                          one-line NOTE and fall back to the `--keep`
                          heuristic for their candidates.
  --dry-run               Print what would be deleted; do not actually
                          delete anything. Exit 0.

OUTPUT
  Either "Nothing to GC.\n" or:
    "Deleted <name> (<backend>)."   per image, or
    "Would delete:\n  <name> (<backend>)"  in --dry-run mode.
```

#### ah vm promote (SC4)

```text
ah vm promote <IMAGE> --to <TAG>

DESCRIPTION
  Repoint a rolling alias (e.g. `:latest`) at a specific image. Useful
  for promoting a candidate build to the rolling tag downstream
  consumers reference. Per-backend semantics: re-tags the named image
  in-place.

ARGUMENTS
  <IMAGE>                 The image whose alias should be re-pointed.

OPTIONS
  --to <TAG>              The new tag to make point at IMAGE.
                          Required.

BEHAVIOR (SC22 C1a)
  Walks the available orchestrators and dispatches to the first one
  that owns IMAGE, then invokes `VmOrchestrator::tag_image(image,
  tag)`. Tart implements this by cloning the source bundle under the
  new name (Tart has no first-class "tag" primitive; aliasing happens
  via clone). Backends that do not implement `tag_image` return
  `VmError::NotAvailable` and the CLI prints a clear "backend X does
  not support tag_image" diagnostic.
```

#### ah vm inspect (SC4)

```text
ah vm inspect <IMAGE> [OPTIONS]

DESCRIPTION
  Print provenance, cache key, and base lineage for a locally cached
  image. Walks every available orchestrator's image store; the first
  one that knows the image wins.

ARGUMENTS
  <IMAGE>                 The image to inspect.

OPTIONS
  --recipe                Print only the recipe TOML embedded in the
                          image's immutable provenance. Fails when the
                          selected image predates recipe provenance.
  --cache-key             Print only the cache key.
  --json                  Emit a versioned JSON object. Applies to the
                          normal view and either projection.

  --recipe and --cache-key are mutually exclusive.

OUTPUT
  The normal human view prints the image, owning backend, integrity
  digest, validated catalog artifact identity, layer, recipe/cache/source
  provenance, execution target, and complete Layer-4 -> Layer-3 ->
  Layer-2 base lineage. An image that is not managed by the local
  starting-point catalog still prints its backend and digest, followed by
  an explicit "metadata: unavailable" line.

  --recipe prints the exact persisted TOML bytes in human mode.
  --cache-key prints the cache key followed by a newline in human mode.

  JSON output always has schema_version, found, and image. The normal
  found=true document also has backend, digest, metadata_source,
  artifact (nullable), and base_lineage. Projection documents add
  projection plus recipe_toml or cache_key. A missing image is a
  successful found=false JSON document with null backend/digest/artifact
  and an empty base_lineage.

  The command validates the selected catalog artifact's canonical
  identity, indexed fields, layer/type continuity, and every persisted
  parent before rendering provenance. An ambiguous or duplicate provider
  reference, malformed/missing lineage, backend read error, or unavailable
  required digest is an error; these conditions are never reported as image
  absence. File-backed VM providers may hash the complete image to produce
  the integrity digest, so inspection cost is proportional to image size and
  hashing failures are fatal. Current local VM/devcontainer builds persist
  verbatim validated recipe TOML, capped at 1 MiB, in immutable catalog
  metadata. AH never substitutes resolved host secret values into these
  bytes, but all user-authored literals are retained and must not contain
  secrets. Normal output does not include recipe TOML; only the explicit
  --recipe projection returns it.
  Reading provider-native metadata directly from images before falling
  back to this catalog remains tracked by SC4.
```

#### ah vm shell (SC4)

```text
ah vm shell <IMAGE> [OPTIONS]

DESCRIPTION
  Boot the named image into a debug VM, open an interactive SSH shell,
  and shut the VM down on exit. Intended for interactively debugging
  recipe stage failures.

ARGUMENTS
  <IMAGE>                 Image name (`<name>:<tag>` or `<name>`).

OPTIONS
  --user <USER>           User to SSH in as.
  --tag <TAG>             Override the tag part of IMAGE.

BEHAVIOR (SC22 C1b)
  Clones IMAGE to an ephemeral VM name (`ah-shell-<image>-<ts>-<pid>`)
  via `create_vm`, boots it via `start_vm`, resolves the SSH endpoint
  via `ssh_endpoint`, then `exec`s an interactive `ssh` child with
  stdin/stdout/stderr inherited. The ephemeral is force-stopped + deleted
  through an RAII guard when the SSH child exits or the process is
  cancelled, so it never leaks. Cloning (vs `tart run` against the
  source bundle directly) preserves the source image from in-place
  mutations.
```

#### ah vm import (SC4)

```text
ah vm import <PATH> --as <NAME> [OPTIONS]

DESCRIPTION
  Sideload a prebuilt artifact (qcow2, OVF, Tart bundle, KubeVirt
  export) into the local image store under the chosen name. Useful for
  shipping golden images out-of-band from CI artifact stores.

ARGUMENTS
  <PATH>                  Path to the artifact on disk.

OPTIONS
  --as <NAME>             The in-store name the import lands under.
                          Required.
  --backend <NAME>        Choose which backend's store receives the
                          import.
  --replace               Atomically replace NAME if it already exists.
                          This is an explicit destructive opt-in and is
                          rejected by backends without safe replacement.

BEHAVIOR (SC22 C1c)
  Validates that PATH exists, then dispatches by backend id:
    Tart: shells out to `tart import <path> <name>` (Tart's own
          loader; handles the bundle format natively).
    QEMU and Lima: stage the complete disk beside the destination while
          holding the alias lock, sync the staged file, atomically rename
          it into place, then sync the image-store directory so the alias
          update is durable across a host crash.
          Existing aliases are refused unless `--replace` is present;
          failures before the atomic rename preserve the old alias. If the
          rename succeeds but syncing the directory fails, the command exits
          non-zero and reports that the complete new alias is already visible
          while crash durability is indeterminate. Callers must inspect the
          alias before retrying and must not assume the old image remains.
    Other backends: bail with a clear unsupported-operation message.
          Tart imports remain create-only; use a unique import name and
          `ah vm promote` when replacement is required.
```

#### ah vm starting-point (SC11)

```text
ah vm starting-point [OPTIONS]

DESCRIPTION
  Materialize a Layer-4 per-commit image on top of a Layer-3 project
  image. The output image is tagged
  `<recipe.name>:startingpoint-<short-sha>` (clean mode) or
  `<recipe.name>:startingpoint-<short-sha>-dirty` (dirty mode) so
  multiple per-commit starting points can co-exist locally without
  name collisions. Internally the command re-uses the `ah vm build`
  driver with a tag override, so cache-key + per-substrate dispatch
  semantics are identical to a normal Layer-3 build.

OPTIONS
  --from-recipe <PATH>    Path to `.ah/devcontainer-recipe.toml` or
                          `.ah/vm-recipe.toml`. Auto-discovered when
                          unset (same walk-up rules as `ah vm build`).
  --clean                 (default) Check out HEAD (or the ref given
                          by `--ref`) on top of the Layer-3 image and
                          run the project's build command. Any local
                          uncommitted changes are dropped inside the
                          image.
  --dirty                 Use a dirty source state already materialized
                          by the cross-environment ah-workspace-delta
                          path. Direct host-share copying is not
                          supported.
                          Mutually exclusive with `--clean`.
  --ref <REF>             Commit ref to materialize in `--clean` mode.
                          Default: `HEAD`.
  --backend <NAME>        Override the auto-selected backend.
  --dry-run               Render the plan and exit without invoking
                          the build.

BEHAVIOR
  - Dirty VM/container starting points are provisioned by computing an
    `ah-workspace-delta` on the host, copying the serialized payload as
    a recipe host file, and applying it inside the target environment
    with `ah workspace delta apply`. Only tracked committed, staged, and
    unstaged source changes are included; untracked host files are not
    copied into cross-OS VM/container starting points.
  - The in-container starting-point stage receives mode + ref via
    `AH_STARTING_POINT_MODE` and `AH_STARTING_POINT_REF` env vars.
    Dirty mode receives `AH_WORKSPACE_DELTA_FILE`; callers that apply a
    delta out of band may set `AH_WORKSPACE_DELTA_APPLIED=1`.
  - When `--dry-run` is set, prints the recipe path, base image,
    base kind (`devcontainer` or `vm`), mode, ref, short SHA, and
    derived tag.

See also: [Session-Starting-Points.md](Session-Starting-Points.md)
§"Starting Point Lifecycle" for the Layer-4 model;
[Project-VM-Recipes.md §"In-container bootstrap"](Project-VM-Recipes.md#in-container-bootstrap)
for the devcontainer carrier.
```

ORCHESTRATOR AUTO-DETECTION:

- **macOS**: Tart (requires `tart` and `sshpass` in `$PATH`) for macOS
  and Linux-ARM guests; Lima (requires `limactl`) for Linux guests.
- **Linux**: QEMU/KVM (requires `qemu-system-*` and `/dev/kvm`).
- **Windows**: Hyper-V (requires Hyper-V feature and PowerShell module).

When `--orchestrator auto` (the default), all backends available on the
current platform are queried. If no orchestrators are available, the
command fails with a descriptive error listing installation options.

### 12) Executor Management (`ah executor ...`)

Commands for provisioning and managing remote executor machines. The primary subcommand is `ah executor provision`, which installs Agent Harbor on a remote machine via SSH or WinRM and optionally enrolls it as an executor.

#### ah executor provision

```text
ah executor provision [OPTIONS]

DESCRIPTION
  Provision a remote machine with Agent Harbor by connecting via SSH (or WinRM
  for Windows targets), detecting the remote operating system, installing AH
  using the appropriate platform-specific method, and optionally enrolling the
  machine as an executor with an access point.

  The provisioning workflow:
  1. Connect to the remote machine via SSH or WinRM
  2. Detect the remote OS (Linux distro/version, macOS, or Windows)
  3. Install Agent Harbor using the platform-appropriate method
  4. Optionally set up ZFS or Btrfs for snapshot support
  5. Optionally enroll the machine as an executor
  6. Verify the installation with `ah health --self-check`

OPTIONS
  --host <USER@HOST>          Remote host in user@host or host format (required).
                              When no user is specified, the current username is used.
  --port <PORT>               SSH port number (default: 22). Ignored with --winrm.
  --identity-file <PATH>      Path to the SSH private key file.
  --winrm                     Use WinRM instead of SSH for Windows targets.
  --setup-zfs                 Set up ZFS on the remote machine for snapshot support.
                              Supported on Linux and macOS. Conflicts with --setup-btrfs.
  --setup-btrfs               Set up Btrfs on the remote machine for snapshot support.
                              Only supported on Linux. Conflicts with --setup-zfs.
  --enroll                    Enroll the machine as an executor after provisioning.
                              Requires --access-point.
  --access-point <URL>        Access point URL for executor enrollment.
                              Required when --enroll is specified.
  --skip-verify               Skip the post-installation `ah health --self-check` step.
```

SUPPORTED PLATFORMS:

- **Linux**: Debian/Ubuntu (apt), Fedora/RHEL (dnf/yum), SUSE (zypper), Arch (pacman), or generic `curl | sh`
- **macOS**: `curl | sh` installer
- **Windows (SSH)**: `winget install` with PowerShell fallback
- **Windows (WinRM)**: Same installation methods via WinRM transport

TRANSPORT DETAILS:

- **SSH**: Uses the system `ssh` and `scp` commands, inheriting the user's SSH agent, key chain, and `~/.ssh/config` settings. Supports all platforms including Windows with OpenSSH.
- **WinRM**: Uses `winrs` on Windows hosts or PowerShell `Invoke-Command` for cross-platform WinRM access. Requires WinRM to be enabled on the target.

EXAMPLES:

```bash
# Provision a Linux machine via SSH
ah executor provision --host user@192.168.1.100

# Provision with custom SSH port and identity file
ah executor provision --host user@server.example.com --port 2222 --identity-file ~/.ssh/id_ed25519

# Provision a Windows machine via WinRM
ah executor provision --host admin@windows-host --winrm

# Provision with ZFS snapshot support
ah executor provision --host user@host --setup-zfs

# Provision, set up Btrfs, and enroll as executor
ah executor provision --host user@host --setup-btrfs --enroll --access-point https://ap.example.com

# Provision without post-install verification
ah executor provision --host user@host --skip-verify
```

### 13) Garbage Collection (`ah gc ...`)

Commands for garbage-collecting cached resources. Currently supports starting-point cache cleanup.

#### ah gc starting-points

```text
ah gc starting-points [OPTIONS]

DESCRIPTION
  Garbage-collect the starting-points cache. Performs a multi-phase cleanup:

  1. Reconciliation sweep: verifies all records against backing snapshots,
     tombstones any whose snapshot is missing.
  2. Purge tombstoned records past retention period.
  3. Remove orphaned starting points (repository no longer known).
  4. Remove stale starting points exceeding max-age.
  5. Detect and remove corrupted or incomplete starting points.
  6. LRU eviction when total cache size exceeds eviction-threshold.
  7. Per-repo quota eviction for repositories exceeding their size limit.

  Reports space reclaimed broken down by category.

OPTIONS
  --tombstone-retention <DAYS>   How long to keep tombstoned records before
                                 purging (default: 30).
  --max-age <DAYS>               Remove starting points older than this many
                                 days (default: 90).
  --eviction-threshold <BYTES>   Total cache size threshold in bytes to trigger
                                 LRU eviction (default: 53687091200 / 50 GiB).
  --per-repo-quota <BYTES>       Per-repository size limit in bytes
                                 (default: 10737418240 / 10 GiB).
  --dry-run                      Show what would be removed without actually
                                 removing anything.
  --json                         Output results in JSON format.
  --known-repos <URL,...>        Comma-separated list of known repository URLs.
                                 Starting points for repos not in this list are
                                 considered orphaned. If omitted, orphan
                                 detection is skipped.
```

EXAMPLES:

```bash
# Run GC with default settings
ah gc starting-points

# Dry run to preview what would be removed
ah gc starting-points --dry-run

# Custom retention and age limits
ah gc starting-points --tombstone-retention 7 --max-age 30

# JSON output for scripting
ah gc starting-points --json

# Detect and remove orphaned starting points
ah gc starting-points --known-repos https://github.com/org/repo1.git,https://github.com/org/repo2.git
```

### 14) Search (`ah search`)

Unified access to the [Semantic Index](Semantic-Index.md). Searches across specs, documentation, memory files, and dependency docs using hybrid BM25 + vector search.

#### ah search

```text
ah search [OPTIONS] <QUERY>

DESCRIPTION
  Search across all indexed content using hybrid keyword + semantic search.
  Returns ranked results with relevance scores and text snippets.

OPTIONS
  --specs                    Limit search to specification files
  --docs                     Limit search to dependency documentation
  --code                     Limit search to code documentation
  --memory                   Limit search to agent memory files
  --mode <hybrid|keyword|grep>  Search mode (default: hybrid)
  --limit <N>                Maximum results (default: 10)
  --format <text|json>       Output format (default: text)
```

EXAMPLES:

```bash
# Search across all indexed content
ah search "how does session forking work"

# Search only specs
ah search --specs "ACP bridge configuration"

# Search dependency docs
ah search --docs "tokio spawn task"

# Search agent memory
ah search --memory "authentication decisions"

# Combine scopes
ah search --specs --memory "sandbox filesystem isolation"

# JSON output for scripting
ah search --limit 5 --format json "workspace detection"
```

#### ah search reindex

```text
ah search reindex [OPTIONS]

DESCRIPTION
  Rebuild the semantic index from scratch.

OPTIONS
  --stats                    Show index statistics after reindex
```

#### ah search refs

```text
ah search refs <FILE>

DESCRIPTION
  Show the cross-reference graph for a document.
```

#### ah search orphans

```text
ah search orphans

DESCRIPTION
  Find indexed documents with no incoming cross-references.
```

### 15) Linting (`ah lint`)

Unified linting for AH-specific file formats. Dispatches to the appropriate linter based on file extension. When invoked without arguments, discovers and lints all known AH file types in the current project.

#### ah lint

```text
ah lint [OPTIONS] [FILE...]

DESCRIPTION
  Lint AH-specific files for structural validity. When FILE arguments are provided,
  each file is routed to the appropriate linter by extension. When no arguments are
  given, discovers and lints all known AH file types in the project.

  Currently supported formats:
    .milestones.org    Milestone file linter (structure, properties, test/path verification)

OPTIONS
  --fix                      Auto-fix issues where possible (passed to sub-linters)
  --check-tests              Only validate test name references (milestone files)
  --check-paths              Additionally verify that every Key Source Files path
                             exists (milestone files). Opt-in for the same reason
                             as `--check-tests`: the pre-commit hook runs plain
                             `ah lint`, which validates structure and vocabulary
                             only, so a path check that walks the tree stays off
                             the commit path and runs where it is asked for.
  --status-gate              Run ONLY the evidence-derived milestone status gate:
                             fail when a milestone whose `:status:` is `completed`
                             has any linked verification test that is not passing.
                             A status must be derived from evidence, not hand-set;
                             this is the CI gate job's flag, kept separate from the
                             structural lint so its report is not diluted by
                             unrelated findings. (Durable-Execution-State-and-HA M8.)
                             It was accepted by the binary and undocumented here
                             until M32's flag-parity test found it.
  --format <text|json>       Output format (default: text)
```

EXAMPLES:

```bash
# Lint all AH-specific files in the project
ah lint

# Lint a specific milestone file
ah lint specs/Public/MVP.milestones.org

# Lint with auto-fix
ah lint --fix specs/Public/MVP.milestones.org

# Lint multiple files (extension determines linter)
ah lint specs/Public/MVP.milestones.org specs/Public/TUI.milestones.org
```

### 16) Milestone Files (`ah milestone`)

Commands for creating `.milestones.org` files. Validation is handled by `ah lint`. See [Milestones-Files.md](../../ah-lib/specs/Milestones-Files.md).

#### ah milestone create

```text
ah milestone create [OPTIONS] <NAME>

DESCRIPTION
  Create a new milestone file with the standard structure (Document, Introduction,
  Milestones sections). The file is created in specs/Public/ by default.

OPTIONS
  --dir <PATH>               Directory to create the file in (default: specs/Public/)
  --milestones <N>           Number of initial milestone stubs (default: 3)
```

EXAMPLES:

```bash
# Create a new milestone file
ah milestone create My-Feature

# Create with custom location and milestone count
ah milestone create --dir specs/Public/AgentHarborFS --milestones 5 Branch-Support
```

### 17) Manager Agent (`ah manager`)

Commands for managing the workspace's [Manager Agent](Manager-Agent.md) and its communication channels. See [Communication-Channels.md](Communication-Channels.md). The Manager Agent supports two execution modes — **transparent workspace** and **opaque API** — described in [Long-Horizon-Task-Execution.md § Manager Agent Execution Modes](Long-Horizon-Task-Execution.md#manager-agent-execution-modes).

#### ah manager join

```text
ah manager join <CHANNEL_TYPE> [OPTIONS]

DESCRIPTION
  Register a communication channel with the current workspace's Manager Agent.

CHANNEL TYPES
  slack        --webhook-url <URL> --bot-token <TOKEN>
  telegram     --bot-token <TOKEN>
  email        --smtp-host <HOST> --from <ADDR> --to <ADDR>
```

#### ah manager channels

```text
ah manager channels

DESCRIPTION
  List registered communication channels and their status.
```

#### ah manager leave

```text
ah manager leave <CHANNEL_TYPE>

DESCRIPTION
  Unregister a communication channel.
```

### 18) Voice (`ah voice`)

Developer and debugging commands for the voice processing pipeline. See [Voice-Channel.md](Voice-Channel.md). For task submission via voice, use `ah task --voice-input`.

#### ah voice record

```text
ah voice record [OPTIONS]

DESCRIPTION
  Record audio from microphone and save to file.

OPTIONS
  --output <PATH>            Output file path (default: recording.wav)
```

#### ah voice transcribe

```text
ah voice transcribe <FILE>

DESCRIPTION
  Transcribe an audio file using the configured ASR provider.
```

#### ah voice correct

```text
ah voice correct <TEXT>

DESCRIPTION
  Test domain error correction on text input.
```

#### ah voice rebuild-dictionary

```text
ah voice rebuild-dictionary

DESCRIPTION
  Rebuild the domain dictionary from the Semantic Index vocabulary.
```

#### ah voice voices

```text
ah voice voices

DESCRIPTION
  List available TTS voices.
```

### 19) Workspace (`ah workspace`)

Commands for managing [Workspaces](Workspaces.md). Workspaces are typically auto-detected, but these commands allow explicit management.

#### ah workspace list

```text
ah workspace list [OPTIONS]

DESCRIPTION
  List workspaces registered with the server.

OPTIONS
  --format <text|json>       Output format (default: text)
```

#### ah workspace show

```text
ah workspace show [NAME]

DESCRIPTION
  Show details about a workspace (repos, manager status, memory files).
```

#### ah workspace create

```text
ah workspace create <PATH> [OPTIONS]

DESCRIPTION
  Explicitly create a workspace at the given directory path.

OPTIONS
  --name <NAME>              Friendly name for the workspace
```

#### ah workspace delta apply

```text
ah workspace delta apply --workspace <PATH> --file <DELTA_JSON>

DESCRIPTION
  Apply a serialized `ah-workspace-delta` payload to a git workspace.
  This is used by VM/devcontainer Layer-4 dirty starting-point stages
  and is also useful for debugging cross-environment workspace
  provisioning.
```

### 20) Direct Agent Launchers (`ah codex`, `ah claude`, …)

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

  Extras (named bundles of skills + MCP servers + plugins + credentials + UI
  surfaces — see Extras.md):
  --with <EXTRA>[:KEY=VALUE]
                          Add a named session-affecting Extra for this launch
                          (repeatable), on top of the union of the tenant / team /
                          workspace / repo enabled Extras (the merged
                          `extras.*.enabled` keys). An optional
                          `:key=value` (repeatable per Extra) sets a per-task
                          option value, layered over the resolved scope options
                          for this one task and validated against the manifest's
                          `[[options]]` schema.
  --without <EXTRA>       Remove a named Extra for this launch (repeatable);
                          removals always win. Also accepted by `ah agent start`.
  --role-with <ROLE>:<EXTRA>[:KEY=VALUE]
                          Attach a session-affecting Extra to a specific role — a
                          session-loop sub-agent (`planning`, `implementation`,
                          `reviewer`, …) or a review role. The role's effective
                          set is `UNION(task session-affecting set, role set)`;
                          repeatable. Only `affects_sessions = true` Extras are
                          eligible per-role. Review-role Extras may instead be
                          declared as the `extras` / `with` / `without` fields on
                          a `[[review_agents]]` entry in `.agents/config.toml`.
  --role-without <ROLE>:<EXTRA>
                          Remove a named Extra from a role's set (repeatable);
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

  # Launch Claude with the figma-wireframing Extra for this task only
  ah claude --with figma-wireframing "Wireframe the pricing page"

  # Set a per-task option value on an Extra for this launch
  ah claude --with repo-stats:window=90d "Summarize this quarter's throughput"

  # Give the reviewer role its own Extra for this launch
  ah claude --role-with reviewer:spec-review "Implement and review the change"
```

### 20a) Provisional Implemented Command Inventory

The following top-level command groups are implemented but remain provisional in this CLI spec until reviewed and accepted or replaced by a user-facing alternative:

- `ah open`: open Agent Harbor URLs in editor integrations.
- `ah editor`: editor integration helpers.
- `ah editor-mux`: editor integration multiplexer helpers.
- `ah messages`: channel message history for chat tools.
- `ah milestone`: milestone file management commands.
- `ah starting-points`: starting-point cache management commands.
- `ah voice`: voice pipeline debugging commands.
- `ah acp`: ACP access-point bridge/client plumbing, separate from the accepted `ah tui acp-client` entrypoint.

### 21) Code (`ah code`)

```text
ah code [PROMPT] [OPTIONS] [-- AGENT_ARGS...]

DESCRIPTION
  Launch a coding/implementation agent. Like the direct agent launchers but
  with an explicit --agent flag (defaulting to Claude) and task executor set
  to native mode.

ARGUMENTS
  PROMPT              Task prompt

OPTIONS
  --agent <TYPE>      Agent software to use (default: claude)
  (All common options from section 20 apply)

EXAMPLES
  ah code "Implement the REST endpoint for user creation"
  ah code --agent codex "Fix the build" --non-interactive
```

### 22) Review (`ah review`)

```text
ah review <COMMAND> [OPTIONS]

DESCRIPTION
  Review code changes or the current tracked codebase using automated review
  agents. In-place reviews run sequentially by default so reviewers see fixes
  from earlier reviewers in the same working copy. Reviews that use workspace
  isolation run all selected reviewers concurrently by default, because each
  reviewer receives a separately prepared workspace.

COMMANDS
  changes [COMMIT|BRANCH|RANGE]
      Review a git diff, commit, branch, or revision range. When the target is
      omitted, reviews staged changes first, then unstaged changes, then the
      last commit.

  codebase
      Review the current tracked codebase without assuming a diff. Use --path
      and --focus to narrow the inspected subsystem or process.

  cleanup <RUN_DIR>
      Clean up reviewer workspaces recorded in <RUN_DIR>/parallel-reviewers.json.
      Also closes tmux review windows whose title matches the review run ID.
      This is normally automatic after a review run reaches its cleanup phase.
      Use it for interrupted or killed review runs, or after a run kept
      workspaces/windows for debugging with --keep-workspaces.

  cleanup-orphans [--root <DIR>] [--dry-run]
      Sweep abandoned reviewer worktrees and branches left behind by previous
      review runs. Walks every direct child of <DIR> (default:
      <repo-root>/target/ah-review/) looking for parallel-reviewers.json
      manifests and runs the same cleanup path as `ah review cleanup` for
      each. After that, scans `git worktree list` for any worktree whose
      branch starts with `ah-review-` and removes it with
      `git worktree remove --force` followed by `git branch -D`. Use this
      after killed or crashed `ah review` runs leave orphans on disk. Do not
      run while a concurrent `ah review` invocation is in progress.

OPTIONS
  --reviewers <LIST>      Comma-separated reviewer types to run (default: all
                           non-conditional reviewers)

                           Available: goal-adherence, test-integrity, security,
                           security-access-control, security-auth,
                           security-execution-boundaries, security-injection,
                           security-secrets, security-lifecycle,
                           dependency-hygiene, architecture, duplication,
                           performance, concurrency, idioms, compatibility,
                           corner-cases, accessibility
  --focus <TEXT>          Free-form review focus instructions. May be repeated.
  --path <PATH>           Constrain the reviewed diff or tracked-file inventory.
                           May be repeated.
  --security              Run the security reviewer.
  --security-suite        Run the full focused security reviewer suite.
  --security-access-control
                          Run the focused authorization/IDOR reviewer.
  --security-auth         Run the focused auth/session security reviewer.
  --security-execution-boundaries
                          Run the focused execution/extension/sandbox boundary
                          reviewer.
  --security-injection    Run the focused injection/unsafe parsing reviewer.
  --security-secrets      Run the focused secrets/data exposure reviewer.
  --security-lifecycle    Run the focused lifecycle/race reviewer.
  --test-integrity        Run the test-integrity reviewer.
  --goal-adherence        Run the goal-adherence reviewer.
  --dependency-hygiene    Run the dependency-hygiene reviewer.
  --architecture          Run the architecture/layering reviewer.
  --duplication           Run the duplication/DRY reviewer.
  --performance           Run the performance reviewer.
  --concurrency           Run the concurrency reviewer.
  --idioms                Run the idioms/conventions reviewer.
  --compatibility         Run the compatibility-policy reviewer.
  --corner-cases          Run the corner-cases reviewer.
  --accessibility         Run the accessibility reviewer.
  --agent <TYPE>          Agent software for reviews (default: claude)
                           Supported direct launchers include claude, codex,
                           copilot, gemini, opencode, qwen, cursor, antigravity, goose, amp,
                           and supported cloud variants. ACP is not supported.
  --model <MODEL>         Model override
  --account <NAME>        Credential account for the selected agent launcher
  --no-sandbox            Disable the launcher sandbox for review agents
  --allow-network <BOOL>  Allow or deny network access in the launcher sandbox
  --web                   Enable web search for agents that support it
  -j, --jobs <N>          Maximum reviewer sessions to run concurrently.
                           Defaults to all selected reviewers when workspace
                           isolation is used, and to 1 for in-place review.
                           Values above the reviewer count are capped. Values
                           above 1 with --working-copy in-place intentionally
                           launch multiple reviewers in the same checkout.
  --merge-policy <POLICY> What to do with the coordinator branch after all
                           reviewers pass. `manual` keeps the current checkout
                           unchanged and prints the merge command for
                           `ah-review/<run-id>` (default). `on-pass`
                           automatically merges a produced coordinator branch
                           back into the invoking branch. Clean reviews with
                           no reviewer branches are a successful no-op.
                           `on-pass` requires an isolated reviewer working
                           copy.
  --push-policy <POLICY>  What to do after a successful automatic review merge.
                           `never` does not push (default). `on-pass` pushes
                           the invoking branch after `--merge-policy on-pass`
                           lands a coordinator branch, and requires the
                           invoking branch to have an upstream configured.
                           Clean reviews with no reviewer branches do not
                           push.
  --multiplexer <TYPE>    Multiplexer for concurrent panes: auto, tmux, zellij,
                           screen, or ah. When omitted for concurrent review,
                           ah auto-detects the active multiplexer environment
                           and falls back to tmux.
  --working-copy <MODE>   Reviewer working copy mode. Defaults to in-place for
                           normal review.
  --fs-snapshots <TYPE>   Snapshot provider for isolated reviewer workspaces.
  --home-isolation <MODE> Controls whether reviewers use an Agent Harbor
                           managed HOME (`isolated`, default) or the caller's
                           existing HOME (`host`). Use `host` when the selected
                           agent must use an existing local login rather than a
                           configured credential account.
  --keep-workspaces       Leave prepared reviewer workspaces and temporary
                           review branches and multiplexer windows behind for
                           debugging. By default, ah review cleans prepared
                           workspaces and closes review windows after reports
                           are archived. Use `ah review cleanup <RUN_DIR>` to
                           remove them later.
  --output-dir <DIR>      Directory for review prompts and JSON outputs
  --prompt-dir <DIR>      Directory for generated reviewer prompts
  --print-prompts         Print generated reviewer prompts before execution
  --dry-run               Generate prompts and command lines without launching
                           review agents

PROMPT TEMPLATE AND PROJECT INSTRUCTION RULES
  `ah review` loads its shared harness, role prompts, and optional fragments
  through ah-lib. All review prompt templates are overridable by the global
  `--ah-lib <PATH>` and `--ah-lib-overlay <PATH>` flags, or by config file
  values under `[ah-lib]` (`path` and `overlay-path`).

  Built-in review templates must be project-agnostic. They must not mention
  repository-specific commands, directory names, products, services, or local
  workflow rules. Project-specific review guidance belongs in an ah-lib overlay,
  preferably in `review-agents/fragments/Project-Instructions.md`. When that
  fragment exists, `ah review` appends it to each generated reviewer prompt
  after the invocation context and before the reviewer role prompt.

  The generated invocation context includes completion policy fields. Shared
  templates must treat those as coordinator-owned instructions: reviewers still
  confirm findings, apply focused fixes, commit reviewer-workspace changes, and
  write the JSON report. Reviewers must not push. Project fragments may explain
  local branch protection, merge queues, or verification commands, but must not
  override the operator-selected `--merge-policy` or `--push-policy`.

  A project fragment may define local verification commands, environment
  requirements, paths that must be present, and repository process conventions.
  It must not weaken the shared harness requirements: reviewers still need to
  confirm issues, create focused fixes, run automated verification for claimed
  fixes, commit their changes in isolated workspaces, and write the strict JSON
  report.

EXAMPLES
  # Review current changes
  ah review changes

  # Review last 3 commits with security and test reviewers
  ah review changes HEAD~3..HEAD --reviewers security,test-integrity

  # Review only security across the tracked codebase
  ah review codebase --security

  # Run the focused security reviewer suite
  ah review codebase --security-suite

  # Run the focused security reviewer suite concurrently in isolated workspaces
  ah review codebase \
    --security-suite \
    --working-copy isolated \
    --multiplexer tmux \
    --focus "Authorization-sensitive APIs"

  # Review a focused authorization-sensitive subsystem
  ah review codebase \
    --security \
    --path services/api \
    --focus "Authorization-sensitive APIs: authentication, object ownership, and cross-account isolation"

  # Cap a concurrent isolated review to 3 active reviewer panes
  ah review codebase \
    --security-suite \
    --working-copy isolated \
    --jobs 3 \
    --multiplexer tmux

  # Deliberately run two reviewers in the same checkout
  ah review codebase --security-suite --working-copy in-place --jobs 2

  # Clean up workspaces from an interrupted review run
  ah review cleanup target/ah-review/<RUN_ID>

  # Sweep all abandoned reviewer worktrees and branches under the default root
  ah review cleanup-orphans
  ah review cleanup-orphans --dry-run

  # Inspect generated prompts and launcher commands without running agents
  ah review codebase --security --focus "process execution boundaries" --dry-run --print-prompts
```

#### ah review milestone

```text
ah review milestone <ID> [FILE] [OPTIONS]

DESCRIPTION
  Review a milestone's changes and, on pass, close it. Runs the integrity +
  completion gate — `ah lint` plus the same checks as `ah milestone check`
  (structural integrity, all deliverables `[x]`, verification criteria
  satisfied), i.e. the `ah milestone complete` check-then-close logic — and ONLY
  if every gate passes flips the milestone's `:status:` to `completed`. On any
  failure it exits non-zero, prints the failing gate, and leaves `:status:`
  unchanged.

  This is the single close step for the agentic outer loop: implement (via
  `ah implement <file> <milestone> "<guidance>"`) → review (via
  `ah review milestone <ID>`). The gate lives in one place — `ah review
  milestone` delegates to the same mechanism as `ah milestone complete` — so the
  loop never hand-edits `:status:`.

  Auto-discovers the milestone file if FILE is omitted.

OPTIONS
  --run-tests           Also run referenced tests before closing.

EXIT CODES
  0   Review passed; milestone status set to `completed`
  1   Review failed; status left unchanged

EXAMPLES
  ah review milestone M2
  ah review milestone M4 specs/Public/Adaptive-Execution-Loops.milestones.org
```

### 23) Milestone Verification (`ah milestone`)

Extended milestone management with automated verification gates.

#### ah milestone create

```text
ah milestone create <NAME> [OPTIONS]

DESCRIPTION
  Create a new milestone file with standard structure.

OPTIONS
  --dir <PATH>          Directory to create the file in (default: specs/Public)
  --milestones <N>      Number of initial milestone stubs (default: 3)
```

#### ah milestone check

```text
ah milestone check [FILE] [OPTIONS]

DESCRIPTION
  Verify milestone file integrity and completion gates. Runs three automated
  checks in sequence:
  1. Structural lint (delegates to `ah lint`)
  2. Completed milestones have all deliverable checkboxes checked
  3. Verification criteria for completed milestones are met

  Auto-discovers the milestone file if FILE is omitted (searches for
  *.milestones.org in the repository).

OPTIONS
  --run-tests           Also run tests referenced by verification criteria

EXIT CODES
  0   All gates pass
  1   One or more gates failed

EXAMPLES
  ah milestone check
  ah milestone check specs/Public/MVP.milestones.org --run-tests
```

#### ah milestone complete

```text
ah milestone complete <ID> [FILE] [OPTIONS]

DESCRIPTION
  Close a milestone through the enforced integrity + completion gate. This is a
  check-then-close operation: it runs `ah lint` plus the same gates as
  `ah milestone check` (structural integrity, all deliverables `[x]`,
  verification criteria satisfied) and ONLY if every gate passes does it flip the
  milestone's `:status:` to `completed`. If any gate fails it exits non-zero,
  prints the failing gate, and leaves `:status:` unchanged.

  Use this as the boundary gate in every orchestrator instead of trusting an
  agent to hand-edit `:status:`, because agents given only prompt instructions
  routinely forget to update the milestone file correctly. Complements
  `ah milestone check`, which only checks and never writes.

  For indexed milestone wikis the status is written to both the root execution
  index and the selected detail page; for split-only directories it is written
  to the detail page.

  Auto-discovers the milestone file if FILE is omitted (searches for
  *.milestones.org in the repository).

OPTIONS
  --run-tests           Also run tests referenced by verification criteria before
                        closing (recommended in CI / autonomous runs)

EXIT CODES
  0   All gates passed; milestone status set to `completed`
  1   One or more gates failed; status left unchanged

EXAMPLES
  ah milestone complete M2
  ah milestone complete M2 specs/Public/MVP.milestones.org --run-tests
```

#### ah milestone list

```text
ah milestone list [FILE]

DESCRIPTION
  List milestones and their status in a table format. Shows milestone ID,
  title, status, and deliverable progress (completed/total).

EXAMPLES
  ah milestone list
  ah milestone list specs/Public/MVP.milestones.org
```

#### ah milestone status

```text
ah milestone status [FILE]

DESCRIPTION
  Show current milestone progress. Displays the current milestone (from
  Document properties), overall completion, and deliverable details for the
  active milestone.

EXAMPLES
  ah milestone status
```

### 24) System Configuration (`ah system`)

Platform-level system configuration. These commands operate on the host
operating system and the AgentHarborFS FSKit extension; on non-macOS platforms
the FSKit-related subcommands return an error.

#### ah system enable-extensions

```text
ah system enable-extensions

DESCRIPTION
  Enable platform-specific system extensions. On macOS 15.4+ this kicks
  fskit_agent so it picks up the AgentHarborFS FSKit extension installed in
  /Applications. Idempotent. On other platforms this is a no-op.

EXIT CODES
  0   Extension enabled (or was already enabled).
  1   Failed to enable the extension.
```

#### ah system create-fskit-image

```text
ah system create-fskit-image [OPTIONS] --capacity-mb <MB> <PATH>

DESCRIPTION
  Create a sparse FSKit backing image at PATH (`mkfile -n`). When
  `--backstore in-memory` is passed, also write the on-disk magic marker
  that the FSKit extension reads at `loadResource` time to opt the mount
  out of kernel-offloaded I/O — without the marker, FSKit routes all I/O
  through `blockmapFile` into the DeviceAllocator, which defeats the
  in-memory backstore entirely. The marker bytes are defined by
  `agentharborfs::modes::FSKIT_INMEMORY_BACKSTORE_MARKER` in Rust and the
  matching `inMemoryBackstoreMarker` constant in the Swift extension; the
  two MUST stay in sync.

  Idempotent: if PATH already exists, the file is left in place and (for
  `--backstore in-memory`) only the marker is rewritten. Resizing an
  existing image is out of scope — remove it first if you need a
  different capacity.

OPTIONS
  --capacity-mb <MB>            Capacity in megabytes. The file is sparse,
                                so actual disk usage is negligible until
                                blocks are written.
  --backstore <BACKSTORE>       `default` (kernel-offloaded I/O via
                                DeviceAllocator/BumpAllocator, used by
                                production) or `in-memory` (user-space
                                ReadWriteOperations, content lives in
                                process memory). Default: `default`.

ARGUMENTS
  PATH                          Output path for the sparse backing image.

PLATFORM
  macOS only.
```

#### ah system mount-fskit-image

```text
ah system mount-fskit-image [OPTIONS] --image <PATH> --mount-point <PATH>

DESCRIPTION
  Attach an FSKit backing image as a raw block device (`hdiutil attach`)
  and mount it via `mount -F -t AgentHarborFS`. Idempotent: if the mount
  point is already mounted, no work is done.

  On the first mount attempt after deploying a new extension, `mount -F`
  may fail because `fskit_agent` still has a stale extension cache. This
  command sends `SIGHUP` to `fskit_agent` and retries once before giving
  up. On any failure the partially-attached device is detached so the
  next invocation starts clean.

OPTIONS
  --image <PATH>                Path to a sparse FSKit backing image.
  --mount-point <PATH>          Mount point. Created if it doesn't exist.
  --device-file <PATH>          Optional file to receive the resulting
                                device path (e.g. `/dev/disk7`) so a
                                subsequent `unmount-fskit` can detach it.

PLATFORM
  macOS only.
```

#### ah system unmount-fskit

```text
ah system unmount-fskit [OPTIONS] --mount-point <PATH>

DESCRIPTION
  Tear down an FSKit volume. Runs `umount` (with `-f` fallback), then —
  if `--device-file` is provided and exists — reads the device path,
  detaches it via `hdiutil detach`, and removes the device file. With
  `--remove-image PATH` the backing image at PATH is also deleted.
  Idempotent in every direction: a missing mount, missing device, or
  missing image is treated as success.

OPTIONS
  --mount-point <PATH>          Mount point to unmount.
  --device-file <PATH>          File written by a previous `mount-fskit-image`
                                run; consumed (read + removed) here.
  --remove-image <PATH>         Also delete the backing image after detach.

PLATFORM
  macOS only.
```

#### ah system configure-fskit-backstore

```text
ah system configure-fskit-backstore [OPTIONS] --capacity-mb <MB> <MOUNT_POINT>

DESCRIPTION
  Switch an already-mounted FSKit volume to the BumpAllocator backstore
  by writing the `user.afs.backstore` xattr that the FSKit extension
  reads in `setXattr`. Uses "capacity" mode: the extension allocates an
  internal temp file of `--capacity-mb` megabytes (sandbox-safe — the
  extension can't open device paths by name from inside its sandbox).

OPTIONS
  --capacity-mb <MB>            BumpAllocator capacity, in megabytes.
  --block-size <BYTES>          Block alignment (default: 4096).

ARGUMENTS
  MOUNT_POINT                   Mount point of an FSKit volume.

PLATFORM
  macOS only.
```

#### Test-filesystem orchestration

`scripts/create-test-filesystems.sh` and `scripts/cleanup-test-filesystems.sh`
use these commands exclusively to set up and tear down the persistent
FSKit InMemory and BumpAllocator mounts under `~/.cache/agent-harbor/`.
The shell never invokes `mkfile`, `hdiutil`, `mount -F`, or `xattr`
directly — every FSKit-format detail (the magic marker, the xattr
schema, the `mount -F` retry on stale extension cache) lives behind the
`ah system` subcommands so the same logic ships to end users.

### Local State

Local enumeration and management of running sessions is backed by the canonical state database described in [State-Persistence.md](State-Persistence.md). The SQLite database is authoritative; no PID files are used.

### Daemonization

`ah webui`, `ah server`, and `ah executor enroll --rest-api yes` all invoke the shared **daemon** path in the codebase.

### Multiplexer Integration

Selection:

- `--multiplexer` config value determines which tool is used. Autodetect if unset (tmux > zellij > screen if found in PATH).

Layout on launch:

- Create a new window in the current session (or create a session if none) with two panes:
  - Right: agent activity (logs/stream)
  - Left: preferred shell or an editor environment in the per-task workspace multiplexer window
    Editor launch is configurable via `tui-user-shell` (string; default: $SHELL). Example: `"lazygit {workspace}"`.
    Recording scope is configurable via `session-recording-scope` with values `agent-tool` (default) or `tui-window`.

Remote attach:

- Using SSH details from the REST service, run the appropriate attach command remotely (e.g., `ssh -t host tmux new-session -A -s ah:<id> ...`).

Devcontainers:

- When `runtime` is `devcontainer`, run the multiplexer and both panes inside the container context. The left pane starts a login shell or editor; the right follows the agent process output.

### Runtime and Workspace Behavior

- Snapshot selection (auto): ZFS → Btrfs → AgentHarborFS → Git. See [FS-Snapshots-Overview](../Public/FS Snapshots/FS-Snapshots-Overview.md).
- In-place runs: `--working-copy in-place` (or `working-copy = "in-place"`) executes directly on the user’s working copy. Snapshots remain available when the selected provider supports in‑place capture (e.g., Git shadow commits, ZFS/Btrfs snapshots). If `--fs-snapshots disable` is set, snapshots are off regardless of working-copy mode. The updated flow above reflects that `fs-snapshots` can still be enabled in in‑place mode.

Commit step details:

- If `create-task-files == yes`: write task file, then create a commit that includes the task file changes and standardized metadata lines.
- If `create-task-files == no` and `create-metadata-commits == yes`: create a metadata-only commit (no task file) on the selected branch; this preserves auditability while keeping the workspace clean.
- If both are disabled for commits: skip the commit step entirely.
- Disabled sandbox local runs require explicit `--sandbox disabled` and may be disabled by admin policy.

### Session Workspace Recording

Before spawning the agent process (local mode), AH writes to the local state DB:

- provider (zfs|btrfs|agentharborfs|git|disable)
- working-copy (auto|cow-overlay|worktree|in-place) — resolved value
- workspace_path (if prepared)
- provider metadata (JSON): e.g., for Git, `shadowRepoPath` and `worktreesDir`; for AgentHarborFS, branch id; for ZFS/Btrfs, dataset/subvolume identifiers

Subsequent FsSnapshots are appended to `fs_snapshots` with provider/ref/path/metadata.

Remote mode: the REST service records equivalent fields in its backend store; the client does not write local DB entries for remote sessions.

- Delivery modes: PR, Branch push, Patch artifact (as in REST spec).

### IDE and Terminal Agent Integration

- Launch IDEs using the `ah session run <SESSION_ID> <PROCESS> [ARGS...]` command, which executes the IDE within the session namespace. Example: `ah session run <SESSION_ID> vscode` or `ah session run <SESSION_ID> cursor`.
- Terminal-based editor alongside the agent is still supported in the multiplexer layout (left pane), configurable via editor settings.

### Examples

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

See [Sandboxing/Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md) for policy configuration and event schema details.
```

Run the TUI against a REST service:

```bash
ah tui --remote-server office-1 --multiplexer tmux
```

Start local REST service and WebUI for a single developer:

```bash
ah webui --local --port 8080 --rest http://127.0.0.1:8081
```

### General Exit Codes

- 0 success; non-zero on validation, environment, or network errors (with descriptive stderr messages).

For detailed exit codes specific to the `ah task` command, see the [Exit Codes](#exit-codes) section above.

### Security Notes

- Honors admin-enforced config. Secrets never printed. `nosandbox` runtime gated and requires explicit opt-in.

Implementation roadmap: TBD - phased delivery of the CLI/TUI, daemon runtime, sandbox commands, and packaging milestones.
