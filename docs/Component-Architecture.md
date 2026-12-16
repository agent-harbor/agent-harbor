<!-- cspell:ignore bidi microbench prereq liblibah lipoes dlopened Unconfigured parameterizes -->

# Agent Harbor Component Architecture

This document is the exhaustive reference for every process, executable,
shim library, long-lived service, and extensibility trait in Agent
Harbor as of the SC1-SC32 consolidation work plus the SC33
documentation pass (mid-2026). It is intended to be read by two
audiences:

- **Operators** deploying AH — workstation, shared bastion, cluster —
  who need to know which processes run where and how they talk to
  each other.
- **Contributors** changing the code, who need to know which crate to
  open for a given responsibility and which spec doc governs it.

The system is shaped around one architectural rule:

> **One topology, always.** A workstation is the degenerate case of the
> distributed deployment, not a separate code path. There is always a
> server and an executor; on a workstation they happen to be
> co-resident and auto-spawn on first CLI use.

The cross-cutting spec for this rule is
[`REST-Service/API.md` §"Single-topology architecture: persistent
executor + server"](../specs/REST-Service/API.md#single-topology-architecture-persistent-executor--server).
The SC tracking plan is
[`AH-Server-Consolidation.plan.org`](../milestones/AH-Server-Consolidation.plan.org).
Two consolidated indices catalogue the deferred work:
[`Linux-Build-Host-Required-Work.md`](../specs/Linux-Build-Host-Required-Work.md)
(needs a Linux build host) and
[`Accumulated-Followups.md`](../specs/Accumulated-Followups.md)
(host-portable follow-ups).

## Overview

### The two long-lived processes per host

Every AH host — workstation, CI worker, cloud VM, container,
Kubernetes pod — runs **at most two** long-lived AH processes:

| Process                      | Role     | Binary subcommand            | Spec                                                                                     |
| ---------------------------- | -------- | ---------------------------- | ---------------------------------------------------------------------------------------- |
| `ah server start`            | server   | `ah server start`            | [`AH-Server-Consolidation.plan.org`](../milestones/AH-Server-Consolidation.plan.org) SC2 |
| `ah server enrollment-agent` | executor | `ah server enrollment-agent` | [`Executor-Enrollment.md`](../specs/Executor-Enrollment.md) §2                           |

Both are the same `ah` binary launched with different subcommands. On
a workstation they are both auto-spawned on demand the first time any
`ah <anything>` invocation needs them (see
[`Auto-Daemonization.md`](../specs/Auto-Daemonization.md)). On
a shared host an operator installs supervised units (systemd /
launchd / Windows SCM) that own the lifecycle.

The pre-SC2 split — a separate `ah daemon serve` for REST + a separate
`ah server start` for fleet QUIC — has been retired. `ah daemon serve`
survives for one release cycle as an alias that redispatches into
`ah server start` (so a predecessor's hot-upgrade dance can spawn a
successor across the rename). The retired surface is summarized in
the "Retired components" appendix at the end of this document.

Many other processes (the recorder, the MITM proxy, the ACP-wrapper
subprocess, agentharborfs-daemon, the multiplexer, the Electron renderer,
…) come and go, but only the two above are persistent. Part 3 of this
document enumerates every kind of process that can be alive in an AH
host.

### Auto-daemonization

Any `ah` invocation that needs the server (the CLI's `DaemonDiscovery`
helper, `ah webui`, the ACP client, agent launchers) lazily spawns
the hidden `ah daemon serve --daemon-child` if the PID file is missing
or stale. The spawned process detaches via `setsid()`, writes its
loopback REST port + control-socket path into the PID file, and
idles out after a configurable inactivity window (default 24 h).

PID-file paths (the file format is the JSON schema in
[`Auto-Daemonization.md` §_PID file_](../specs/Auto-Daemonization.md#pid-file)):

- Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/server.pid`
- macOS: `~/Library/Application Support/agent-harbor/server.pid`
- Windows: `%LOCALAPPDATA%\agent-harbor\server.pid`

During the deprecation window a backward-compatible symlink at the
old `daemon.pid` path is also written, so an Electron build looking
for the old name still finds the new process. The symlink removal is
tracked as SC7.

The executor (`ah server enrollment-agent`) has the same on-demand
shape: socket activation (or a server-side `systemctl start` /
`launchctl kickstart`) brings it up when work appears, an idle window
shuts it down when there's nothing to do.

### The four-layer image model + two flavours

Every VM and devcontainer artifact AH ships fits in a four-layer
stack:

| Layer | Built by                                                               | Cadence                | Owns                                                                |
| ----- | ---------------------------------------------------------------------- | ---------------------- | ------------------------------------------------------------------- |
| 1     | Upstream OS / cloud vendor (Ubuntu, macOS, Debian, NixOS, AWS AMIs, …) | Vendor's own           | Pristine OS                                                         |
| 2     | `ah-vm-image-templates` (NixOS flake or Packer + Dockerfile)           | Per AH release         | `ah` binary, enrollment stack, agentic toolchain, FSKit ext (macOS) |
| 3     | `ah vm build` driven from `<project>/.ah/vm-recipe.toml`               | Per project, on-demand | Language runtimes, devshell caches, plugin closures, test binaries  |
| 4     | `ah vm starting-point` (per commit, per branch)                        | Per session            | Workspace files materialized for the agent to start from            |

From SC27 (VM bases) and SC28 (devcontainer bases) onward, Layer 2
ships in **two parallel flavours per OS family**:

- **Family A (NixOS-based)** — built from this repo's flake
  (`nixosConfigurations.ah-linux-nixos-base-<arch>` for VMs;
  `packages.<system>.ah-devcontainer-nixos-base` for devcontainers).
  `pkgs.ah` resolves against the image's own Nix store, eliminating
  the cross-store interpreter mismatch SC26 documented.
- **Family B (Ubuntu-based)** — built from a Dockerfile that runs
  `install/install.sh --native` and pulls a static-musl `ah` from
  `apt.agent-harbor.com`.

Recipes pick a flavour with `[base].flavor = "nixos" | "ubuntu"`.
The governing specs are
[`Cloud-VM-Base-Images.md` §3.1](../specs/Cloud-VM-Base-Images.md#31-linux-image-flavors-sc27)
(VMs) and
[`Nix-Devcontainer/Devcontainer-Design.md` §"Layered Images"](../specs/Nix-Devcontainer/Devcontainer-Design.md)
(devcontainers).

---

# Part 1 — Executables

Every binary that AH ships, including helper tools, FFI hosts, mocks,
test fixtures, and the bundled third-party agents. Source of truth:
`find crates -name "Cargo.toml" -exec grep -lE '^\[\[bin\]\]' {} +`
across `crates/` (one workspace member per row in §1.2).

## 1.1 `ah` — the unified binary

`ah` is a single Rust binary (`crates/ah-cli`, target `ah`) that
exposes the entire user-facing surface as clap subcommands. There is
no `ahd`, no `ah-server`, no `ah-tui` standalone binary — every
subcommand is reachable from the same `ah <...>` entrypoint. The
inventory below is generated from `crates/ah-cli/src/lib.rs`
(`enum Commands` + `enum AgentCommands`).

### 1.1.1 Top-level subcommands

| Subcommand                  | Source module                          | Purpose                                                                       |
| --------------------------- | -------------------------------------- | ----------------------------------------------------------------------------- |
| `ah acp`                    | `src/acp.rs`                           | ACP bridge (forwards stdin/stdout to a running ACP gateway over UDS / WS).    |
| `ah tui`                    | `src/tui.rs`                           | Launches the SC30 ratatui dashboard (Part 3.7).                               |
| `ah task <sub>`             | `src/task.rs`                          | Create / list / cancel tasks against the REST surface.                        |
| `ah scheduled-task`         | `src/scheduled_task.rs`                | Manage cron-driven tasks (Phase S.8 — `/api/v1/scheduled-tasks`).             |
| `ah agent <sub>`            | `src/agent/`                           | Per-session agent control surface (Part 1.1.2).                               |
| `ah ask`                    | `src/ask.rs`                           | One-shot Q&A against a chat service or local agent.                           |
| `ah research`               | `src/research_cmd.rs`                  | Deep research workflow (multi-source brief synthesis).                        |
| `ah spec`                   | `src/spec.rs`                          | Generate a specification suite from feature briefs.                           |
| `ah plan`                   | `src/plan.rs`                          | Render a milestone plan from specs + features.                                |
| `ah show-sandbox-execution` | `src/show_execution.rs`                | Replay a sandbox execution from the local store.                              |
| `ah config <sub>`           | `src/config.rs` + `config_commands.rs` | Read / write the layered config (`config.toml` + project + CLI flags).        |
| `ah health`                 | `src/health/`                          | Aggregate self-test (agents, browsers, caches, credentials, fs snapshots, …). |
| `ah onboard`                | `src/onboard/`                         | Interactive first-run wizard.                                                 |
| `ah open`                   | `src/open.rs`                          | Resolve `agent-harbor://` URLs into editor / browser launches.                |
| `ah login`                  | `src/login/`                           | Platform auth (device flow + browser flow + PKCE).                            |
| `ah logout`                 | `src/logout.rs`                        | Revoke the local session and lock the vault.                                  |
| `ah credentials <sub>`      | `src/credentials/`                     | Per-agent token management (Codex, Claude, Cursor, Gemini, …).                |
| `ah browser-profiles`       | `src/browser_profiles/`                | Manage authenticated browser profiles for chat services.                      |
| `ah daemon <sub>`           | `src/daemon/`                          | Lifecycle of the unified daemon — see Part 1.1.3.                             |
| `ah webui`                  | `src/webui.rs`                         | Discover-or-spawn the unified server and print its REST URL.                  |
| `ah completions`            | `src/completions.rs`                   | Print shell completions.                                                      |
| `ah repo <sub>`             | `src/repo.rs`                          | VCS-aware repository helpers.                                                 |
| `ah snapshot`               | `src/snapshot_cmd.rs`                  | REST-mediated AgentHarborFS snapshot CLI.                                     |
| `ah branch`                 | `src/rest_branch_cmd.rs`               | REST-mediated AgentHarborFS branch CLI.                                       |
| `ah feedback`               | `src/feedback_cmd.rs`                  | Submit human feedback on a session.                                           |
| `ah search`                 | `src/search.rs`                        | Search project documentation.                                                 |
| `ah starting-points`        | `src/starting_points.rs`               | Manage Layer-4 starting-point artifacts.                                      |
| `ah server <sub>`           | `src/server/`                          | Long-lived server processes — see Part 1.1.4.                                 |
| `ah executor <sub>`         | `src/executor/`                        | Provision a new executor over SSH/WinRM.                                      |
| `ah login <sub>`            | `src/login/`, `src/enroll/`            | Unattended enrollment and the per-host enrollment registry (Part 3.2).        |
| `ah editor` / `editor-mux`  | `src/editor.rs`, `src/editor_mux.rs`   | Editor integration helpers (VS Code, Cursor, Windsurf launchers).             |
| `ah gc`                     | `src/gc.rs`                            | Garbage-collect old snapshots, recordings, starting points.                   |
| `ah lint`                   | `src/lint.rs`                          | Lint AH-specific files (`.status.org`, `.milestones.org`, `.plan.org`).       |
| `ah manager <sub>`          | `src/manager.rs`                       | Manager Agent communication channel commands.                                 |
| `ah messages`               | `src/messages.rs`                      | Chat-channel message history (Telegram / Slack / email / IRC / Matrix).       |
| `ah milestone <sub>`        | `src/milestone.rs`                     | Milestone-file management.                                                    |
| `ah session <sub>`          | `src/session_cmd.rs`                   | Session export / import / resume.                                             |
| `ah system <sub>`           | `src/system.rs`                        | Platform-level system configuration.                                          |
| `ah vm <sub>`               | `src/vm/`                              | VM management (build, shell, import, gc, promote, starting-point — Part 5).   |
| `ah voice`                  | `src/voice.rs`                         | Voice pipeline debugging.                                                     |
| `ah workspace <sub>`        | `src/workspace_cmd.rs`                 | Workspace management (list, show, create).                                    |
| `ah desktop <sub>`          | `src/use_cmd/desktop/`                 | Desktop automation (accessibility tree, OCR, key/mouse actions).              |

Direct agent launchers (each delegates to the matching `AgentExecutor`
impl — see §4.9):

| Subcommand    | Backing executor (`crates/ah-agents/src/`) |
| ------------- | ------------------------------------------ |
| `ah claude`   | `claude.rs::ClaudeAgent`                   |
| `ah codex`    | `codex.rs::CodexAgent`                     |
| `ah copilot`  | `copilot.rs::CopilotAgent`                 |
| `ah gemini`   | `gemini.rs::GeminiAgent`                   |
| `ah goose`    | `goose/mod.rs::GooseAgent`                 |
| `ah amp`      | `amp.rs::AmpAgent`                         |
| `ah cursor`   | `cursor.rs::CursorAgent`                   |
| `ah opencode` | `opencode.rs::OpenCode`                    |
| `ah qwen`     | `qwen.rs::QwenAgent`                       |

Workflow commands (composite agent workflows):

- `ah code` — launch a coding/implementation agent (`src/code.rs`).
- `ah review` — automated code review: argument parsing, the daemon-backed
  dispatch, the run's record, and the public `merge` / `cleanup` /
  `cleanup-orphans` / `milestone` commands in `src/review/`; the loop itself is
  the ah-lib workflow `ah-lib/loops/review-fan-out.ts`, which launches every
  reviewer as an orchestration-SDK session.
- `ah implement` — implement milestones from a plan file
  (`src/implement.rs`).

### 1.1.2 `ah agent <sub>` family

These run inside the per-session context. Source: `src/agent/`.

| Subcommand                   | Module                                                                                              | Purpose                                                                        |
| ---------------------------- | --------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| `ah agent branch`            | `agent/branch.rs`                                                                                   | Interactive branch management (create, enter, list, delete).                   |
| `ah agent fs <sub>`          | `agent/fs.rs`                                                                                       | AgentHarborFS branch / snapshot operations (talks to `agentharborfs-daemon`).  |
| `ah agent workspace`         | `agent/workspace.rs`                                                                                | Per-session workspace preparation.                                             |
| `ah sandbox` (top level)     | `sandbox.rs`                                                                                        | Run a command inside the configured sandbox substrate.                         |
| `ah agent access-point`      | `agent/access_point.rs` (hidden alias for `ah server start`)                                        | The actual server-side loop — see Part 1.1.4.                                  |
| `ah executor enroll`         | `agent/enroll.rs` (deprecated; writes the same registry row as the unattended `ah login`)           | Legacy alias of the unattended `ah login` enrollment.                          |
| `ah agent start`             | `agent/start.rs` (hidden — replaced by the direct launchers `ah codex` / `ah claude` / `ah cursor`) | Legacy unified entry; spawns an agent under the recording stack.               |
| `ah agent models`            | `agent/models.rs`                                                                                   | List available models for an agent.                                            |
| `ah agent record`            | (via `ah_tui::record`)                                                                              | Record a session interactively for replay.                                     |
| `ah agent replay`            | (via `ah_tui::replay`)                                                                              | Replay an AHR file.                                                            |
| `ah agent branch-points`     | (via `ah_tui::record`)                                                                              | List branch points in a recording.                                             |
| `ah agent follow-cloud-task` | `cloud_coding.rs`                                                                                   | Monitor a cloud-coding task end-to-end.                                        |
| `ah agent ask-expert`        | `cloud_coding.rs`                                                                                   | Submit a research brief to ChatGPT/Claude/Gemini/Grok over browser automation. |
| `ah agent audit`             | `agent/audit.rs`                                                                                    | Query sandbox filesystem access audit logs.                                    |
| `ah agent followers <sub>`   | `agent/followers.rs`                                                                                | Fleet follower operations (start, stop, status).                               |
| `ah agent status`            | `agent/status.rs`                                                                                   | Display session/fleet status (supports JSON + SSE).                            |

### 1.1.3 `ah daemon <sub>` family

| Subcommand                             | Module                | Purpose                                                                                                                                                                      |
| -------------------------------------- | --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah daemon serve`                      | `daemon/serve.rs`     | Deprecation alias for `ah server start`. SC2 kept this name for one release so a pre-SC2 hot-upgrade dance can spawn a post-SC2 successor across the rename. SC7 removes it. |
| `ah daemon status`                     | `daemon/status.rs`    | Report liveness from the PID file.                                                                                                                                           |
| `ah daemon activate-installed-version` | `daemon/activate.rs`  | Hot-upgrade activator — atomically swap the active installed-version directory and hand off the running daemon (Part 3.11).                                                  |
| `ah daemon cleanup-installed-version`  | `daemon/activate.rs`  | Reap an old installed version once live references drain.                                                                                                                    |
| `ah daemon activate-root` (hidden)     | `daemon/activate.rs`  | Pre-installed-version compatibility alias.                                                                                                                                   |
| `ah daemon footprint`                  | `daemon/footprint.rs` | Measure daemon RSS / FD / threads / idle CPU at three load points and emit JSON. Feeds the Regime A vs Regime B decision in `Auto-Daemonization.md`.                         |

### 1.1.4 `ah server <sub>` family

| Subcommand                                      | Module                                        | Purpose                                                                                                                                                                                                                                                                                                                                                       |
| ----------------------------------------------- | --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah server start` (also `ah server` flat form)  | `agent/access_point.rs::AccessPointArgs::run` | The SC2 unified server — Part 3.1.                                                                                                                                                                                                                                                                                                                            |
| `ah server enrollment-agent`                    | `server/enrollment_agent.rs`                  | The per-host executor daemon — Part 3.2.                                                                                                                                                                                                                                                                                                                      |
| `ah server bootstrap-from-carrier` (hidden)     | `server/bootstrap_from_carrier.rs`            | BI2 oneshot — `ExecStart` of `ah-bootstrap.service` (Linux) and the equivalent macOS `LaunchDaemon`. Reads the cloud-delivered carrier, seeds `enrollments.toml`, signals `ah-enrollment-daemon.service`.                                                                                                                                                     |
| `ah server drop-privs-exec` (hidden, Unix-only) | `server/drop_privs_exec.rs`                   | SC21 E1+E2 internal wrapper: setgroups/setgid/setuid then `execve` the target binary. Used by `InVmLocalServices::execute_agent` so the agent runs as `agent` while the recorder's LaunchDaemon runs as `ah-enroll`.                                                                                                                                          |
| `ah server run-as-user` (hidden, Windows-only)  | `server/run_as_user.rs`                       | M13 internal wrapper, the Windows counterpart of `drop-privs-exec`: duplicates the resolved user's existing logon-session token (`WTSQueryUserToken`, no stored credential), `LoadUserProfileW`s their hive, and `CreateProcessAsUserW`s the agent. Used by `InVmLocalServices::execute_agent` so a service-hosted daemon never runs an agent as LocalSystem. |
| `ah server install` (macOS-only)                | `server/install.rs`                           | SC22 C2 — install the unified server as a LaunchAgent (per-user) or LaunchDaemon (system-wide) and `launchctl bootstrap` it.                                                                                                                                                                                                                                  |

### 1.1.5 Other helper subcommand groups inside `ah`

- The enrollment forms of `ah login` (`src/login/enrollment.rs`, over the
  registry operations in `src/enroll/`): the operator surface for the
  enrollment registry, which replaced `ah enroll` (Login-First-Onboarding
  M6). The unattended form (`ah login --bootstrap-token[-file]`,
  `--identity-provider …`) writes an operator enrollment;
  the subcommands `list`, `status`, `pause`, `resume`, `set-default`,
  `reload` and `share --team` manage enrollments; `ah logout --enrollment
<NAME>` removes one; and `ah login service enable / disable / status /
restart / set` dispatches through the SC2 `ServiceActivator` per OS
  (`crates/ah-cli/src/server/service_activator.rs`).
- `ah executor` (`src/executor/`): `executor/provision.rs` ships the
  SSH / WinRM provisioning flow that installs `ah` on a remote host
  and enrolls it. The `RemoteTransport` trait there has two impls
  (`SshTransport`, `WinRmTransport`).
- `ah credentials` (`src/credentials/`): commands cover `store`,
  `share`, `sync`, `refresh`, `remote-refresh`, and `web-reauth` —
  the SC20 credentials surface (Part 4.12).
- `ah login` (`src/login/`): device flow + browser flow + PKCE for
  platform auth (`device_flow.rs`, `browser_flow.rs`, `pkce.rs`,
  `session.rs`).
- `ah health` (`src/health/`): self-test aggregator with sub-modules
  for `agents`, `browser_profiles`, `caches`, `credentials`,
  `fs_snapshot`, `starting_points`, `terminal`.
- `ah vm` (`src/vm/`): the SC4 image-build CLI, drives the recipe
  driver (`crates/ah-vm-recipe/src/driver.rs`). Subcommands: `build`,
  `rebuild`, `shell`, `import`, `gc`, `promote`, `inspect`, `push`,
  `starting-point`.

### 1.1.6 Global flags

`--self-digest` (global): print the SHA-256 of the running `ah`
binary and exit. Consumed by the recipe-driver cache-key composition
(SC4 §"Cache key composition" field 4); when the binary cannot be
self-located, prints the literal `unknown`.

`--fs-snapshots`, `--experimental-features`, `--non-interactive`,
`--json`, `--ah-lib`, `--ah-lib-overlay` are the other globals —
documented in `crates/ah-cli/src/lib.rs`.

## 1.2 Helper binaries shipped alongside `ah`

Each row below is a separately-named workspace binary. The set was
generated from `find crates -name "Cargo.toml" -exec grep -lE
'^\[\[bin\]\]' {} +`. Probe / test-fixture binaries are grouped at
the end.

### 1.2.1 Production helpers

| Binary                      | Crate                                    | Purpose                                                                                                                                                                                                                                     |
| --------------------------- | ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-image-credential-guard` | `ah-image-credential-guard`              | Packer post-processor CLI. Walks a mounted Layer-2 image and exits non-zero if any forbidden credential artifact is detected (SSH host keys, machine-id, history files, …). Also scans OCI container-disk layer tarballs via `--oci-layer`. |
| `llm-api-proxy`             | `llm-api-proxy` (binary `llm-api-proxy`) | The MITM-LLM proxy in standalone mode. Runs as a per-session helper inside the recording stack (Part 3.5) and as a long-lived shared proxy for multi-session setups (Part 3.14).                                                            |
| `agentharborfs-control-cli` | `agentharborfs-control-cli`              | Send AgentHarborFS control-plane requests via the FUSE mount's `ioctl`. Operator tool for inspecting snapshots, branches, and PID overlays.                                                                                                 |
| `agentharborfs-daemon`      | `agentharborfs-daemon`                   | The per-mount AgentHarborFS daemon — Part 3.3.                                                                                                                                                                                              |
| `agentharborfs-fskit-host`  | `agentharborfs-fskit-host`               | macOS FSKit adapter host (for development; in production this is the Xcode FSKit extension bundle inside `Agent Harbor.app` — Part 1.4.1).                                                                                                  |
| `agentharborfs-fuse-host`   | `agentharborfs-fuse-host`                | Linux + macOS FUSE adapter (libfuse / macFUSE). Mounts AgentHarborFS volumes.                                                                                                                                                               |
| `agentharborfs-fuse`        | `agentharborfs-fuse`                     | Standalone FUSE binary distributed in the `agent-harbor-fs` package; mounts an AgentHarborFS workspace.                                                                                                                                     |
| `ah lint`                   | `ah-cli`                                 | In-process linter for `.status.org` / `.milestones.org` / `.plan.org` files per `ah-lib/specs/Milestones-Files.md`.                                                                                                                         |
| `ah-background`             | `ah-background`                          | The Background Process (Tier 1): tray icon, global shortcuts, Slint composer launcher, voice entry and notifications; started by the GUI (§3.15).                                                                                           |
| `ah-macos-launcher`         | `ah-macos-launcher`                      | macOS sandbox launcher (library + binary). Spawns child processes under the per-session sandbox profile.                                                                                                                                    |
| `ah-vm-provision`           | `ah-vm-provision`                        | Idempotent VM provisioning over SSH for AH fleets. Drives a chain of `ProvisionStep` impls per OS.                                                                                                                                          |
| `ah-remote-build`           | `ah-remote-build`                        | Remote build execution on VMs after Mutagen sync.                                                                                                                                                                                           |
| `ah-mutagen-sync`           | `ah-mutagen-sync`                        | Mutagen-based file synchronization for multi-OS VM fleets.                                                                                                                                                                                  |
| `ah-remote-exec`            | `ah-remote-exec`                         | Reusable SSH execution abstraction; runs as a CLI for ad-hoc execution and as a library for `ah-vm-provision` / `ah-remote-build`.                                                                                                          |
| `ah-fleet-orchestrator`     | `ah-fleet-orchestrator`                  | Fleet orchestration for multi-OS VM testing. Drives leader+followers across Linux/macOS/Windows hosts.                                                                                                                                      |
| `ah-fleetctl`               | `ah-fleetctl`                            | Controller CLI for multi-OS fleets (mock-capable for harness tests).                                                                                                                                                                        |
| `ah-followerd`              | `ah-followerd`                           | Follower-side daemon driver for multi-OS testing. Runs on the follower host and exposes the execution surface the orchestrator drives.                                                                                                      |
| `ah-cloud-noop`             | `ah-cloud-adapter-noop`                  | Reference no-op cloud adapter binary — used by adapter conformance tests and as a template for new cloud adapters.                                                                                                                          |
| `ah-admin-api`              | `ah-admin-api`                           | Admin dashboard backend API.                                                                                                                                                                                                                |
| `ah-harness-vm-test`        | `ah-harness-vm`                          | Test isolation harness for VM-level integration tests.                                                                                                                                                                                      |
| `mock-agent`                | `mock-agent` (binary `mock-agent`)       | Scenario-driven ACP agent fixture. Loads a scenario file or directory and replays the ACP event sequence as a real ACP agent process.                                                                                                       |
| `sbx-helper`                | `sbx-helper`                             | Sandbox helper binary that becomes PID 1 in a Linux sandbox (namespaces + cgroup + filesystem mounts).                                                                                                                                      |
| `cargo-test-catalog`        | `cargo-test-catalog`                     | Test-catalog inspector (also runs as `cargo test-catalog`).                                                                                                                                                                                 |
| `loop-driver-poc`           | `loop-driver-poc`                        | Loop driver proof-of-concept — drives a session loop end-to-end against the local snapshot stack.                                                                                                                                           |

### 1.2.2 Test / development fixtures

These binaries ship in the workspace tree but are only built when
running tests or harness scripts. They are not part of a release.

| Binary                                                                                                                       | Crate                                   | Purpose                                                                         |
| ---------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- | ------------------------------------------------------------------------------- |
| `tui-test`                                                                                                                   | `ah-tui-test`                           | TUI smoke harness; drives the dashboard against a fake input stream.            |
| `tui-testing-cmd`, `test-guest`                                                                                              | `tui-testing`                           | TUI testing utility + a guest process that runs inside the harness.             |
| `agentharborfs-microbench`                                                                                                   | `agentharborfs-microbench`              | AgentHarborFS microbenchmarks.                                                  |
| `nilfs2-vs-agentharborfs`                                                                                                    | `agentharborfs-bench`                   | NILFS2 vs AgentHarborFS comparative benchmark.                                  |
| `agentharborfs-e2e-test-helper`                                                                                              | `agentharborfs-e2e-tests`               | Worker that runs operations under interpose / FUSE / FSKit for the e2e suite.   |
| `agentharborfs-interpose-shim32-detect`                                                                                      | `agentharborfs-interpose-shim32-detect` | Reports whether 32-bit interpose support is available on the host.              |
| `sandbox_test_helper`                                                                                                        | `ah-sandbox-windows-e2e-tests`          | Windows sandbox e2e helper.                                                     |
| `test_helper`, `spawn_tree`, `mixed_output`, `fork_writer`, `connect_probe`, `passthrough_controlled`, `https_origin_client` | `ah-command-trace-e2e-tests`            | Helpers exercising each interception path of the command-trace shim.            |
| `get_final_path_probe`, `nt_query_dir_probe`, `deferred_delete_probe`, `cross_proc_dup_probe`                                | `ah-cli`                                | Windows AgentHarborFS probes invoked from the FSKit/WinFsp adapter test suites. |
| `exec-test-parent` / `-child` / `-child-cli` / `-parent-cli`                                                                 | `ah-logging`                            | Exec-tree fixtures the logging-init tests use.                                  |
| `inspect_ahr`                                                                                                                | `ah-recorder` (`tests/tools/`)          | AHR file inspector for debugging recordings.                                    |
| `daemon_deployed_version_activation`                                                                                         | `ah-cli` (test bin)                     | Activation-store integration test fixture.                                      |
| `hang_*` family + `progress_*` family                                                                                        | `ah-hang-diag-fixtures`                 | Process-state fixtures driving the `ah-hang-diag` classifier suite.             |
| `ah-harness-vm-test`                                                                                                         | `ah-harness-vm`                         | VM-level integration harness binary (also listed above).                        |

## 1.3 Bundled third-party agent binaries

The Layer-2 base images and the macOS `.app` bundle ship third-party
agent binaries alongside `ah` so that the direct launchers in §1.1
work without an extra install step. The set is documented in
[`3rd-Party-Agents/`](../specs/3rd-Party-Agents/) and in the
per-agent `AgentExecutor` impls under `crates/ah-agents/src/`. The
binaries are:

- `codex` (OpenAI Codex / `codex-cli`).
- `claude` (Anthropic Claude Code CLI).
- `cursor-cli` (Cursor Agent CLI).
- `gemini` (Google Gemini CLI).
- `goose` (Block Goose).
- `amp` (Sourcegraph Amp).
- `opencode` (OpenCode).
- `qwen` (Qwen Code).
- `copilot` (GitHub Copilot CLI).

Each is invoked from its `AgentExecutor` impl. See §4.9 for the trait
and the impl-to-binary mapping.

## 1.4 Platform-specific bundles

### 1.4.1 macOS — `Agent Harbor.app`

`apps/macos/AgentHarbor/` (driven by `project.yml`, built with
`build-universal.sh` + `build-rust-libs.sh`). The bundle contains:

- **Electron main + renderer** (`electron-app/`) — Part 3.9.
- **The unified `ah` binary** at
  `Contents/Resources/cli/ah-<arch>` — Electron shells out to this
  for every operation.
- **FSKit extension** (Xcode-built target wrapping
  `crates/agentharborfs-fskit-unified` as a `staticlib`) — see §2.4.
- **`agentharborfs-daemon`** as a LaunchAgent template.
- **`com.agent-harbor.server.plist`** LaunchAgent template for the
  unified server (`packaging/macos/com.agent-harbor.server.plist`).
- **`com.agent-harbor.bootstrap.plist`** for the bootstrap-from-carrier
  oneshot (`packaging/macos/com.agent-harbor.bootstrap.plist`).

### 1.4.2 Linux — native packages

`packaging/nfpm/` produces `.deb` / `.rpm` / `.apk` packages that
install:

- `/usr/bin/ah` (and `agentharborfs-*` helpers from §1.2).
- The systemd units in `packaging/systemd/`:
  - `ah-bootstrap.service` (BI2 oneshot).
  - `ah-fs-snapshots-daemon.service` (AgentHarborFS daemon supervised mode).
  - `ah-imds-firewall.service` (SC13 IMDS leak guard).
- The `apt.agent-harbor.com` repo metadata files.

The Linux AppImage is the Electron app's; `packaging/portable/`
produces a tarball with no system-wide install.

### 1.4.3 Linux containers — GHCR images

`packaging/devcontainers/` produces the OCI images published to
`ghcr.io/agent-harbor/...`. The end-user image built from
`packaging/docker/` is discontinued, and the directory is gone
([`Packaging.md`](../specs/Packaging.md#discontinued-the-docker-image)). The full inventory
(VM bases, devcontainer bases, KubeVirt container-disk images) is
documented in [`Cloud-VM-Base-Images.md`](../specs/Cloud-VM-Base-Images.md)
and [`Nix-Devcontainer/Devcontainer-Design.md`](../specs/Nix-Devcontainer/Devcontainer-Design.md).

### 1.4.4 Windows — MSI installer

`packaging/windows/` (in progress, tracked under M16 platform work)
will produce an MSI that installs `ah.exe`, `agentharborfs-daemon.exe`,
WinFsp prereq, and the Windows SCM service unit driven by
`WindowsScmActivator` (§4.14).

## 1.5 User-facing editor integrations

The `ide-plugins/` tree ships three first-party editor extensions
that surface Agent Harbor inside the user's editor. None of them
embed AH logic locally — they discover the host's `ah` daemon,
talk to it over the REST + SSE surface (§3.1.1, §12.1), and render
the shared `webui/shared/` ViewModels into editor-native UI
(sidebars, panels, sessions). The shared ViewModels live at
`webui/shared/src/viewmodel/` and are consumed by all three
plugins.

The umbrella spec is
[`specs/Editor-Support/Editor-Support.md`](../specs/Editor-Support/Editor-Support.md);
each editor has its own PRD listed below.

### 1.5.1 `ide-plugins/vscode/` — VS Code / Cursor / Windsurf / VSCodium extension

TypeScript extension built with Vite. Source:
`ide-plugins/vscode/src/` (entry point `extension.ts`); manifest
at `ide-plugins/vscode/package.json`.

Activation events (`package.json::activationEvents`):
`onStartupFinished`, `onUri`, `onCommand:agentHarbor.daemon.showDiagnostics`,
`onCommand:agentHarbor.openDocumentation`, `onCommand:agentHarbor.uri.open`,
`onCommand:agentHarbor.sidebar.focus`, `onFileSystem:agentharborfs`,
`onView:agentHarbor.sidebar`.

Contributions (`package.json::contributes`):

- `viewsContainers.activitybar`: an `agentHarbor` activity-bar
  container with the Agent Harbor icon.
- `views.agentHarbor`: a `webview` sidebar view
  (`agentHarbor.sidebar`).
- `chatSessions`: registers the `agent-harbor` chat-session
  provider type (gated by `agentHarbor.sidebar.surface ∈ {chat-sessions, both}`
  and the proposed `chatSessionsProvider` API).
- Commands: `Show Daemon Diagnostics`, `Open Documentation`,
  `Focus Sidebar`, `Open URI`, `Open Terminal in Focused Task`,
  `Scope to Focused Task`.
- A `capabilities.virtualWorkspaces` declaration for the
  `agentharborfs://` virtual workspace mode.

Key modules in `ide-plugins/vscode/src/`:

- `daemon-discovery.ts` — finds the running `ah` daemon via the
  `webui.pid` file (and falls back to `ah webui --background`
  auto-start when `agentHarbor.autoStartDaemon` is enabled).
- `daemon-client.ts` — typed REST + SSE bridge backed by
  `@agent-harbor/rest-client` and `@agent-harbor/sse-client`
  (from `js-libs/`).
- `webview-host.ts` (`AgentHarborSidebarProvider`) — hosts the
  SolidJS webview that imports `@agent-harbor/webui-shared`
  components directly.
- `chat-sessions.ts` (`AgentHarborChatSessionsController`) — the
  Agent HQ chat-sessions surface.
- `agentharborfs.ts` (`AgentHarborFsController`) — the `agentharborfs://`
  `FileSystemProvider`.
- `scm.ts` (`AgentHarborScmController`) — per-task SCM
  integration.
- `uri-handler.ts` (`AgentHarborUriHandler`) — `vscode://agent-harbor/…`
  deep links.
- `window-broker.ts` (`EditorWindowBroker`) — implements the
  `agentHarbor.workspaceMode` modes (`window-per-task`,
  `multi-root-worktrees`, `protocol-branch-workspace`).
- `workspace-folders.ts` (`WorkspaceFoldersVM`) — the workspace-
  folders ViewModel binding.
- `sidebar-focus.ts` — the focus-sidebar command sequence.
- `webview/` — the SolidJS webview app entry
  (`index.tsx` + `api-bridge.ts` + `share-task.ts`).

AHR events the extension consumes (via the SSE stream): task
lifecycle (`task.*`), agent activity (`activity.*`), feedback
requests, and the session-listing diff for the sidebar.

User-facing surfaces: Activity-Bar entry, sidebar webview,
focus-task command palette items, `agentharborfs://` virtual-workspace
support, and the Agent HQ chat-sessions surface when enabled.

Tested with WDIO + `wdio-vscode-service` (the only platform that
can drive VS Code's nested webview iframes); see
`ide-plugins/vscode/test/wdio/` and the test scripts in
`package.json::scripts` (`test:wdio:*`).

Spec.
[`specs/Editor-Support/VS-Code-Extension-PRD.md`](../specs/Editor-Support/VS-Code-Extension-PRD.md).

### 1.5.2 `ide-plugins/emacs/` — GNU Emacs 29+ package

Elisp package `agent-harbor.el` (`Package-Requires: ((emacs
"29.1"))`). Top-level entry: `agent-harbor.el` requires the
sibling modules and exposes `;;;###autoload` entry points
`agent-harbor` (open the side window), `agent-harbor-daemon-…`,
`agent-harbor-branchfs-…`, `agent-harbor-mux-…`,
`agent-harbor-scm-…`, `agent-harbor-workspace-…`, and the URI
handlers `agent-harbor-uri-open` / `agent-harbor-uri-handle-arg`.

Module layout (`ide-plugins/emacs/*.el`):

- `agent-harbor-daemon.el` — daemon discovery + state machine
  (`disconnected` / `starting` / `connected`).
- `agent-harbor-rest.el` — typed REST client.
- `agent-harbor-sse.el` — SSE stream subscription.
- `agent-harbor-events.el` — event dispatcher to consumers.
- `agent-harbor-models.el` — mirrored shared ViewModel data
  (`cl-defstruct`s).
- `agent-harbor-sidebar.el` — the side-window UI.
- `agent-harbor-timeline.el` — activity-card timeline view.
- `agent-harbor-task-entry.el` — new-task entry view.
- `agent-harbor-reply.el` — feedback-reply view.
- `agent-harbor-mux.el` — terminal-multiplexer integration
  (paired with §4.5 `EmacsMultiplexer`).
- `agent-harbor-scm.el` — per-task SCM integration (Magit-aware).
- `agent-harbor-branchfs.el` — BranchFS path handling.
- `agent-harbor-workspace.el` — workspace + sandbox indicator.
- `agent-harbor-uri.el` — URI-scheme handler.
- `agent-harbor-voice.el` — voice-input integration.
- `agent-harbor-faces.el` — header-line faces.

Distribution adapters:

- `ide-plugins/emacs/doom/modules/tools/agent-harbor/` — Doom
  Emacs module.
- `ide-plugins/emacs/spacemacs/layers/agent-harbor/` — Spacemacs
  layer.

Tests under `ide-plugins/emacs/tests/` (E2E, timeline, models,
task-entry/reply, workspace).

User-facing surfaces: `*Agent Harbor*` side window with header-
line connection indicator, `C-c h` prefix keymap, Magit-aware
SCM integration, sandbox indicator on workspace buffers.

Spec.
[`specs/Editor-Support/Emacs-Extension-PRD.md`](../specs/Editor-Support/Emacs-Extension-PRD.md).

### 1.5.3 `ide-plugins/nvim/` — Neovim 0.10+ plugin (+ Vim 9 shim)

Lua-first plugin with a Vim 9 fallback shim. Layout:

- `ide-plugins/nvim/plugin/agent_harbor.vim` — Vim 9 entry stub
  (registers `:AgentHarbor*` commands, `agent-harbor://` autocmds,
  and short-circuits when Neovim is detected so the Lua side
  takes over).
- `ide-plugins/nvim/autoload/agent_harbor.vim` — Vim 9 autoload
  implementations called by the user-commands above.
- `ide-plugins/nvim/ftplugin/agent-harbor.lua` — filetype
  registration for `agent-harbor://` buffers.
- `ide-plugins/nvim/lua/agent-harbor/init.lua` — main module;
  `require`s the sibling Lua modules and exposes `setup()`,
  `statusline()`, and the command implementations.

Lua module layout (`ide-plugins/nvim/lua/agent-harbor/`):

- `config.lua` — user configuration + defaults.
- `daemon.lua` — daemon discovery + state.
- `rest.lua` — REST client.
- `sse.lua` — SSE subscription.
- `events.lua` — event dispatcher.
- `panel.lua` — the side panel.
- `timeline.lua` — activity-card timeline.
- `accordion.lua` — collapsible card rendering.
- `task-entry.lua` — new-task entry view.
- `reply.lua` — feedback reply view.
- `models.lua` — mirrored shared ViewModel tables.
- `workspace.lua` — workspace state.
- `mux.lua` — multiplexer integration (paired with §4.5
  `NeovimMultiplexer` / `VimMultiplexer`).
- `scm.lua` — per-task SCM integration.
- `branchfs.lua` — BranchFS path handling.
- `uri.lua` — URI-scheme handler.
- `voice.lua` — voice-input integration.
- `highlights.lua` — highlight groups.
- `test.lua` — test-mode entrypoints.

User-facing surfaces: `:AgentHarbor`, `:AgentHarborNew`,
`:AgentHarborGoto`, `:AgentHarborShareTask`, `:AgentHarborReply`,
`:AgentHarborVoice`, `:AgentHarborDocs`, `:AgentHarborDaemon`
commands; a side panel with a configurable statusline icon;
`agent-harbor://` virtual-buffer URIs.

Tests live under `tests/ide-e2e/vim/` (Lua/Neovim path; see also
the Vim 9 fallback host at
`tests/ide-e2e/vim/tests/support/vim9_host.rs`, §4.35).

Spec.
[`specs/Editor-Support/Vim-Extension-PRD.md`](../specs/Editor-Support/Vim-Extension-PRD.md).

---

# Part 2 — Shim libraries (in-process dylib injections)

Shim libraries are loaded into other processes via
`DYLD_INSERT_LIBRARIES` (macOS), `LD_PRELOAD` (Linux), or DLL Detours /
import-table patching (Windows). They expose no CLI and have no main
thread of their own — they live for the duration of the host process.

Source-of-truth inventory:
`find crates -name "Cargo.toml" -exec grep -lE '"cdylib"|"dylib"' {} +`.

| Crate                            | Output                                                                                              | Crate-type                  | Loaded into                                                                                                                                                                                                                                                                                                                                                                                                            |
| -------------------------------- | --------------------------------------------------------------------------------------------------- | --------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-command-trace-shim`          | `libah_command_trace_shim.{so,dylib}` / `.dll`                                                      | `cdylib`                    | Every recorded agent process (and its descendants).                                                                                                                                                                                                                                                                                                                                                                    |
| `agentharborfs-interpose-shim`   | `libagentharborfs_interpose_shim.dylib` (macOS/Linux), `agentharborfs_interpose_shim.dll` (Windows) | `cdylib`                    | Every process that opts into the AgentHarborFS **interpose filesystem transport** (`--fs-snapshots agentharborfs-interpose`). Not macOS-only: the Windows build is the subject of `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`. Distinct from `ah-sandbox-interpose-shim` on the row below, which is the _sandbox-isolation_ shim — see `Local-Sandboxing-on-Windows.md` § 1.1 for the two axes. |
| `ah-sandbox-interpose-shim`      | `ah_sandbox_interpose_shim.dll` (Windows-only)                                                      | `cdylib`                    | Sandboxed processes on Windows; intercepts filesystem, network, and process-creation calls.                                                                                                                                                                                                                                                                                                                            |
| `agentharborfs-ffi`              | `libagentharborfs_ffi.{a,dylib,dll}`                                                                | `cdylib`+`staticlib`+`rlib` | Linked into the FSKit extension bundle (statically) and into language bindings (dynamically).                                                                                                                                                                                                                                                                                                                          |
| `agentharborfs-fskit-sys`        | `libagentharborfs_fskit_sys.{a,dylib}`                                                              | `staticlib`+`cdylib`+`rlib` | The C ABI surface the macOS FSKit extension consumes from Swift.                                                                                                                                                                                                                                                                                                                                                       |
| `agentharborfs-fskit-unified`    | `libagentharborfs_fskit_unified.a`                                                                  | `staticlib`                 | Linked into the macOS FSKit extension bundle (Xcode target).                                                                                                                                                                                                                                                                                                                                                           |
| `agentharborfs-fskit-bridge`     | `libagentharborfs_fskit_bridge.dylib`                                                               | `cdylib`                    | Swift-callable bridge; loaded by the FSKit extension at runtime.                                                                                                                                                                                                                                                                                                                                                       |
| `libah-expected-events-notifier` | `liblibah_expected_events_notifier.{so,dylib}` + `rlib`                                             | `cdylib`+`rlib`             | C-compatible shared library that lets external processes push "expected event" notifications into `llm-api-proxy`.                                                                                                                                                                                                                                                                                                     |

## 2.1 `ah-command-trace-shim` (SC17 trace shim)

`crates/ah-command-trace-shim` produces a `cdylib` baked into the
Layer-2 image at `/usr/local/lib/ah-trace-shim.{so,dylib}` (SC17). The
recorder env-injects it via:

- Linux: `LD_PRELOAD=/usr/local/lib/ah-trace-shim.so`.
- macOS: `DYLD_INSERT_LIBRARIES=/usr/local/lib/ah-trace-shim.dylib`.

Intercepts: `execve`, `posix_spawn`, `fork`, `clone`, `open`, `close`,
`write`, `close` (for file-close → `FileWritten`), socket calls (for
LLM-API redirect to the MITM proxy). Emits records to the recorder
over a per-session control socket. The handler list lives in
`crates/ah-command-trace-shim/src/`.

**Status.** Shipped (SC17). End-to-end shim → AgentHarborFS snapshot
triggering shipped in SC31 (see §3.3, §6.3).

## 2.2 `agentharborfs-interpose-shim` (AgentHarborFS interpose _transport_)

> **Two similarly-named shims, one per axis.** This crate implements the
> AgentHarborFS **filesystem transport** selected by
> `--fs-snapshots agentharborfs-interpose`. § 2.3's
> `ah-sandbox-interpose-shim` implements the **sandbox isolation mode**
> selected by `--sandbox-mode interpose`. They are orthogonal and both can
> be loaded at once; see `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
> § 1.1. On Windows the shipping filesystem transport is WinFsp, so this
> crate is a measurement instrument and parity vehicle there, not the
> product path.

`crates/agentharborfs-interpose-shim` is the AgentHarborFS data-plane
bypass. It builds for macOS, Linux **and Windows** (the Windows build is a
Detours-injected DLL; see `src/windows/`). When `AgentHarborFsMode::Interpose` is active for a session, this
shim is injected into the agent process and hooks the file API
(POSIX on Unix, Win32 + NT on Windows) so reads/writes go through a
handle passed by `SCM_RIGHTS` (Unix) or `DuplicateHandle` (Windows)
straight into the AgentHarborFS overlay, bypassing the FUSE/WinFsp
adapter entirely for bulk data I/O. The
control plane still talks to `agentharborfs-daemon` via CFMessagePort.

Used in the macOS Tart dev image and in the `Agent Harbor.app`
bundle. Test harness:
`crates/agentharborfs-interpose-e2e-tests/` (mentioned in the existing
§9; the crate is not in the e2e crates list above because the
e2e binary lives in `agentharborfs-e2e-tests` under
`agentharborfs-e2e-test-helper`).

## 2.3 `ah-sandbox-interpose-shim` (Windows sandbox interpose)

Windows-only `cdylib` that intercepts filesystem, network, and
process-creation calls in sandboxed processes. Loaded via DLL
injection. Provides equivalent guarantees to the Linux/macOS sandbox
substrates for Windows agents.

## 2.4 FSKit extension bundle (macOS)

The FSKit extension is an Xcode-built `.appex` inside `Agent
Harbor.app/Contents/PlugIns/`. The Swift code wraps the static
library produced by `agentharborfs-fskit-unified` (which in turn pulls in
`agentharborfs-fskit-sys`, `agentharborfs-ffi`, and `agentharborfs-core`). The
extension registers itself with macOS so that an `AgentHarborFsMode::FSKit`
session can mount a per-process AgentHarborFS volume.

Build glue: `apps/macos/AgentHarbor/build-rust-libs.sh` cross-compiles
the staticlib for both architectures and lipoes them together.

## 2.5 WinFSP host (Windows)

`crates/agentharborfs-winfsp-host` builds against WinFSP's user-mode
filesystem framework. Not a shim per se (it's a separate executable
process), but it is the Windows analog of FSKit + FUSE — listed here
because the FsSnapshotProvider trait (§4.4) treats all three
identically.

## 2.6 FUSE adapter (Linux)

Two crates split the work:

- `crates/agentharborfs-fuse-host` — library + binary host for libfuse /
  macFUSE.
- `crates/agentharborfs-fuse` — standalone `agentharborfs-fuse` binary
  distributed in the `agent-harbor-fs` package.

Plus the in-tree FUSE adapter for the in-VM AgentHarborFS mode used by
SC31's `InVmLocalServices`.

## 2.7 Browser-credentials migration

`crates/browser-credentials-migration` is a library (no `cdylib`) but
exposes the `CookieReader` / `CookieWriter` traits with impls for
Chromium (`chromium.rs`) and Firefox (`firefox.rs`). Loaded
in-process by `ah-cli`'s `browser_profiles` subcommand to migrate
cookies and credentials between browsers.

## 2.8 `libah-expected-events-notifier`

`crates/libah-expected-events-notifier` produces a
C-compatible shared library used by external processes (most
notably the in-VM `ah server enrollment-agent`) to push "expected
event" notifications into a running `llm-api-proxy`. The notifier
is dlopened by the proxy; clients link against the static surface
exposed in the `rlib` output.

---

# Part 3 — Long-lived processes (what's running at any moment)

This part enumerates every kind of process that can be alive in an
Agent Harbor host. "Long-lived" here means: lasts at least the
duration of a single session — short-lived helper invocations (`ah
session list`, `ah --self-digest`) are not included.

## 3.1 `ah server start` — the unified server process

**Description.** The single long-lived per-host server. Hosts the
REST/SSE/WebSocket API, the fleet QUIC endpoint executors connect
back to, the ACP gateway, the control socket, the `TaskManager`
socket, the AHR recording aggregator, and the tray-metrics SSE feed.
One process per OS user; auto-spawned on demand; supervised by
launchd/systemd on hosts that want it.

This is the consolidation of what used to be two processes
(`ah daemon serve` + `ah server start` access-point), per SC2.

**Spec.**
[`AH-Server-Consolidation.plan.org`](../milestones/AH-Server-Consolidation.plan.org)
SC2 (consolidation contract);
[`Auto-Daemonization.md`](../specs/Auto-Daemonization.md)
(lifecycle); [`REST-Service/API.md`](../specs/REST-Service/API.md)
(REST contract).

**Key source files.**

- `crates/ah-cli/src/agent/access_point.rs` — the consolidated
  entrypoint (`AccessPointArgs::run`); hosts the fleet QUIC acceptor
  and constructs the `UnifiedServerConfig` consumed by both halves.
- `crates/ah-cli/src/daemon/{mod,runtime,serve,activate,upgrade,status,footprint}.rs`
  — SC2 split of the old monolithic `daemon.rs`; `serve.rs` is the
  thin deprecation alias that redispatches to `ah server start`.
- `crates/ah-rest-server/` — REST API implementation. 63 handler
  modules under `src/handlers/` (sessions, tasks, workspaces,
  executors, recordings, agentharborfs branches, snapshots, starting
  points, VM sessions, scheduled tasks, delegated agents, chat
  bridges, voice, OAuth, platform-bot surfaces, …). Plus middleware
  (`src/middleware/`), an `AppState`, executor presence registry, and
  the in-process `SvidIssuer`.
- `crates/ah-daemon/` — shared lifecycle helpers (PID file, client
  discovery, recorder, uploader, control RPC). To be renamed to
  `ah-server-host` in a follow-up.
- `crates/ah-cli/src/webui.rs`, `tui.rs`, `acp.rs` — discover-or-spawn
  callers that auto-daemonize via
  the hidden `ah daemon serve --daemon-child`.
- `packaging/macos/com.agent-harbor.server.plist` — LaunchAgent
  template for workstation supervised mode.
- `packaging/sc27-base-images/ubuntu/ah-server-enrollment-agent.service`
  - analogous systemd units for the Family-B base image.

### 3.1.1 REST API surface

The Axum-based REST listener binds at `127.0.0.1` on a free port by
default (overridable with `--rest-host` / `--rest-port` /
`AH_REST_HOST` / `AH_REST_PORT`). Handler modules cover the full
surface listed above; the OpenAPI assembly lives at
`crates/ah-rest-server/src/handlers/openapi.rs`.

Mock implementations for testing:

- `crates/ah-rest-server/src/bin/mock_server.rs` — scenario-driven
  mock used by `just manual-test-tui-remote-rust-mock` and the
  Electron test harness.
- `webui/mock-server/` — minimal Node.js server for fast Electron CI.
- `crates/ah-scenario-format/` — shared scenario parser + playback
  consumed by the TUI dashboard, the Rust mock server, and the LLM
  API proxy.

### 3.1.2 Fleet QUIC service

The server's fleet QUIC endpoint (bound via `--fleet-listen`) is what
enrolled executors dial into for the long-lived bidirectional control
channel ("Hello"/"HelloAck" handshake, then `ControlMessage` frames +
`PullRpcRequest` streams). The cert presented to executors is issued
by the same in-process `SvidIssuer` that REST `/executors/enroll`
uses, so an executor that redeems its JWT for an SVID also gets a
trust bundle that validates the fleet QUIC cert (SC3 / SC22-D2 —
closes the SC2-verifier's regression).

Key files:

- `crates/ah-cli/src/agent/access_point.rs::handle_executor_connection`
  — per-connection driver; runs the Hello/HelloAck handshake on a bidi
  stream and registers the executor into the REST-side
  `ExecutorPresenceRegistry`.
- `crates/ah-rest-server/src/executor_presence.rs` — shared
  `ExecutorPresenceRegistry` the fleet acceptor writes to and the
  REST `/vm-sessions/launch` handler polls.
- `crates/ah-rest-server/src/executor_routing.rs` —
  `StaticExecutorRouter` that owns "session-id → executor-connection"
  routes for pull-RPC dispatch. See §4.7.

### 3.1.3 ACP gateway

A Unix-domain socket at `ah_acp_bridge::default_uds_path()` accepts
ACP (Agent Client Protocol) JSON-RPC connections from IDEs (Cursor,
Windsurf, the AH TUI / WebUI). Routes them to the appropriate ACP
agent process (configured via `--acp-agent-cmd`, optionally
auto-discovered via `--acp-standard-agents`).

Disable with `--no-acp`; override the socket path with `--acp-sock`.

Code: `crates/ah-cli/src/agent/access_point.rs` (intercept +
relay), `crates/ah-acp-bridge/`, `crates/ah-agents/src/acp.rs`,
`crates/ah-rest-server/src/acp/` and `acp_bridge.rs`.

### 3.1.4 Auto-daemonization handoff

`ah` CLI commands discover an already-running server via the PID
file. If no PID file exists (or the recorded PID is stale), they
spawn the hidden `ah daemon serve --daemon-child` (with `--rest-host …`
where a caller needs one), wait up to the daemon discovery timeout (120 s;
`AH_DAEMON_DISCOVERY_TIMEOUT` overrides it, see
[Auto-Daemonization.md](../specs/Auto-Daemonization.md)) for the new
server's PID file to materialize, and proceed.

Discovery is read-only for observer commands (`ah session list`, `ah
session show`) — they connect if a server is already running but do
not spawn one themselves, so polling utilities don't accidentally
materialize state.

Code: `crates/ah-daemon/src/client.rs` (`Spawner` trait,
`ProductionSpawner` impl), `crates/ah-daemon/src/spawn.rs`,
`crates/ah-cli/src/webui.rs`, `crates/ah-cli/src/tui.rs`,
`crates/ah-cli/src/acp.rs`.

### 3.1.5 PID + control sockets

The PID file is the single source of truth for "is a server running
here and where". A separate Unix-domain control socket
(`--control-sock`, default
`$XDG_RUNTIME_DIR/agent-harbor/control.sock` on Linux) hosts the
control-plane RPC used by `ah daemon stop`, `ah daemon status`, the
hot-upgrade dance (`--upgrade-from`), and the `ah server install /
uninstall` plist helpers.

### 3.1.6 Shared `SvidIssuer`

`crates/ah-rest-server/src/enrollment/svid.rs::SvidIssuer` is a small
in-process certificate authority that issues short-lived X.509 leaf
certs for the enrollment workflow. Two consumers, one CA:

- REST `/executors/enroll` issues leaf certs to enrolling executors
  in exchange for a valid JWT bootstrap token (or a verified cloud
  IID — see §3.5 below).
- The fleet QUIC server uses the same issuer to mint its own server
  cert (`build_server_tls_from_shared_issuer`), guaranteeing that an
  enrolled executor's trust bundle validates the fleet endpoint it
  dials back into.

`SvidIssuer::from_pem_materials` accepts an operator-supplied PEM CA
pair for production deployments; in workstation mode the server mints
a self-signed CA persisted under
`$XDG_CONFIG_HOME/agent-harbor/server-identity.{crt,key}`.

## 3.2 `ah server enrollment-agent` — per-host executor (host AND in-VM)

**Description.** The persistent per-host process that drives session
execution: spawning agent processes, recording PTY + LLM-API + command
traces, materializing workspaces, streaming AHR records and pull-RPC
responses back to whichever server owns the session. One daemon per
host, multiplexing N enrolled servers per
[`Executor-Enrollment.md` §2.2](../specs/Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon).

This is the M1-LR1 enrollment-agent, untouched by the SC2 server
consolidation. On a workstation it auto-spawns and enrolls with the
local server; on a cloud VM (or container) it auto-spawns at first
boot and enrolls with the remote server whose URL appears in the
in-VM `bootstrap.json`. The **same** binary runs on the host AND
inside every VM/container the host launches — this is the SC8 / SC10
"in-VM looks identical to local" architectural goal.

**SC32 — Unified RunningAgent surface.** Each spawned agent process
is addressed through the `RunningAgent` trait
([`RunningAgent.md`](../specs/RunningAgent.md)). The daemon
holds `AcpRunningAgent` for ACP agents, `PtyRunningAgent` for TUI
agents, and exposes both behind the same REST endpoints
(`POST /sessions/{id}/input | /model | /permissions/{req_id}`) so
the local server's in-process clients and remote `RemoteRunningAgent`
callers share one wire protocol.

**Spec.** [`Executor-Enrollment.md`](../specs/Executor-Enrollment.md);
[`Cloud-VM-Bootstrap-Wire.md`](../specs/Cloud-VM-Bootstrap-Wire.md)
for the bootstrap handoff; [`RunningAgent.md`](../specs/RunningAgent.md)
for the SC32 trait.

**Key source files.**

- `crates/ah-cli/src/server/enrollment_agent.rs` — the subcommand
  entrypoint.
- `crates/ah-cli/src/server/enrollment_pool.rs` — the
  `EnrollmentPool` + `ProductionConnector` that drive N parallel QUIC
  connections, one per enrollment, each maintained by a SPIFFE /
  Files / Vault / Exec `IdentityProvider`. The pool's `Connector`
  trait has a production impl and test impls (`TestConnector` in
  `crates/ah-cli/tests/enrollment_daemon_reconnect.rs` and
  `crates/ah-cli/tests/enrollment_pool_multiplexer.rs`).
- `crates/ah-cli/src/server/enrollment_ipc.rs` — the local IPC
  sockets agent processes connect to (`task_manager.sock`,
  `notification.sock`).
- `crates/ah-cli/src/server/bootstrap_from_carrier.rs` — the
  one-shot reader that parses the in-VM bootstrap carrier (virtio-fs
  share / cloud-init / fw_cfg / `AH_BOOTSTRAP_PAYLOAD_BASE64` env
  var for the SC10 devcontainer path) and seeds `enrollments.toml`.
- `crates/ah-cli/src/server/in_vm_local_services.rs` — the
  `InVmLocalServices` impl of the `LocalServices` trait the pull-RPC
  dispatcher consumes; this is where in-VM agent spawning + recording
  - SC31 AgentHarborFS snapshot triggering lives.
- `crates/ah-cli/src/server/pull_rpc_dispatcher.rs` — the pull-RPC
  loop that reads `PullRpcRequest` frames from the server and
  dispatches them through `LocalServices`. See §4.6.
- `crates/ah-cli/src/server/perm_setup.rs`,
  `service_activator.rs`, `drop_privs_exec.rs`, `install.rs` —
  system integration (Unix groups for IPC access, systemd/launchd
  activators, privilege-drop exec, install/uninstall of the OS unit).
- `crates/ah-enroll-config/` — the `enrollments.toml` schema +
  registry; mutable, hot-reloaded.
- `crates/ah-identity-provider/` — the SC20-finished pluggable
  `IdentityProvider` (SPIFFE / Files / Vault / Exec). See §4.3.

### 3.2.1 Multi-server enrollment (one daemon, N enrolled servers)

A single executor host can enroll with multiple servers. All
enrollments are multiplexed inside one daemon process; each
enrollment owns its own QUIC connection, SVID, identity-provider
context, and uploader replay buffer. Records carry an `enrollment`
selector that the daemon's router uses to pick the outbound
connection.

Operator surface: the unattended `ah login --bootstrap-token[-file] …`
and `ah login list / status / pause / resume / set-default / reload`,
with `ah logout --enrollment <NAME>` to remove an enrollment.
Implementation: `crates/ah-cli/src/login/enrollment.rs` +
`crates/ah-cli/src/enroll/` + `crates/ah-enroll-config/`. The OS-unit
lifecycle is owned by `ah login service {enable,disable,status,restart}`
and dispatches via the SC2 `service_activator.rs` per OS.

### 3.2.2 In-VM execution

When the host server dispatches an `ExecuteAgent` pull-RPC over the
executor's QUIC connection, the in-VM enrollment-agent's
`InVmLocalServices::execute_agent` spawns the agent under the SAME
recording stack `ah agent record` uses on the host — the SC8 + SC17
realization of the "in-VM looks identical to local" goal.

The fused recorder is a `PassthroughRecorder` (`crates/ah-recorder/`)
with four observers wired up (full description in §6.1 below).

### 3.2.3 Pull-RPC dispatcher

The in-VM daemon services pull-RPC requests over its QUIC connection
back to the host server. The dispatcher
(`crates/ah-cli/src/server/pull_rpc_dispatcher.rs`) reads
`PullRpcRequest` frames from the executor's bidi stream and calls
into the `LocalServices` trait. `InVmLocalServices` implements the
nine methods the host server may need to invoke on a session's
executor:

- `execute_agent` — launch an agent under the recording stack (SC7 +
  SC8 + SC17).
- `get_session_diff` — unified diff of the session's branch vs base
  (SC9).
- `get_session_diff_path` — single-path view of the above (SC9 +
  SC21).
- `list_branches` — enumerate workspace heads (SC21).
- `branch_status` — head + dirty state for one branch (SC21).
- `branch_diff` — unified diff for one branch vs base (SC21).
- `read_branch_file` — file at branch head (SC21).
- `write_branch_file` — commit-on-branch a single file (SC21).
- `get_session_logs` — paginated session log slice (SC8 / SC21).

The host's REST handlers (`/api/v1/sessions/{id}/diff`,
`/agentharborfs/branches/{id}/diff`, `/sessions/{id}/files/...`,
`/sessions/{id}/logs`) forward each call as the corresponding
`PullRpcRequest::*` over the session's executor connection (the
`StaticExecutorRouter` maps session-id to executor-connection at
`ExecuteAgent` dispatch time).

## 3.3 `agentharborfs-daemon` (per-mount, host + in-VM)

The per-mount AgentHarborFS daemon. Runs on the host for workspace
isolation and runs in every VM/container after SC31 baked it into the
SC27 / SC28 base images.

**Source.** `crates/agentharborfs-daemon` (the daemon binary lives at
`crates/agentharborfs-daemon/src/bin/agentharborfs-daemon.rs`; the library
exposes `AgentHarborFsDaemon::handle_client_connection`).

**Sockets.**

- Linux (in-VM and host): `/var/lib/agentharborfs-daemon/agentharborfs.sock`.
- macOS: CFMessagePort for the control plane; SCM_RIGHTS file
  descriptor passing for the interpose data plane.
- Windows: WinFSP named pipes.

**Supervised mode.**

- NixOS module: `nix/nixos-modules/agentharborfs-daemon.nix` (Family A).
- Ubuntu systemd unit:
  `packaging/sc27-base-images/ubuntu/agentharborfs-daemon.service`
  (Family B).
- Devcontainer entrypoint shim forks the daemon when the binary is
  present (SC28).
- macOS: LaunchAgent template in the `.app` bundle.

**SC31 wiring.** `InVmLocalServices::execute_agent` instantiates an
`AgentHarborFsProvider` per session (kind chosen from
`ExecuteAgentRequest.fs_snapshots`), pivots the agent's cwd to the
branch's `/branches/<id>/...` exec path, and threads an
`AgentHarborFsSnapshotTrigger` into the SC17 command-trace shim handler so
each `FileWrite` event captures a CoW snapshot — completing the
`AHR-Event-Fusion.md` §Design primary trigger contract and closing
[`Accumulated-Followups.md` §1.2](../specs/Accumulated-Followups.md#12-snapshot-trigger-filewritten--agentharborfs-snapshot--shipped-sc31).

## 3.4 Per-session passthrough recorder

`crates/ah-recorder/src/passthrough_recorder.rs` — the
`PassthroughRecorder` runs as a child of the enrollment-agent for the
duration of a session. It owns the PTY pair the agent runs under,
fans out PTY bytes to disk + the AHR uploader, and exposes the
observer interface the command-trace shim, the LLM proxy, and the
session-file watcher push records into.

In SC32 the recorder is surfaced through `PtyRunningAgent`
([`RunningAgent.md`](../specs/RunningAgent.md)) so the same
REST endpoints that drive ACP agents also drive PTY-recorded ones.

## 3.5 Per-session TLS MITM proxy

`crates/llm-api-proxy` — runs as a per-session helper invoked by the
recorder. Intercepts the agent's HTTPS to OpenAI / Anthropic / Gemini
/ Cursor and emits `LlmRequest` AHR records with the full
provider-superset `TokenUsage` payload. SC17 baked the dev CA into
the base image (`/usr/local/share/ah-mitm/ca.{pem,fingerprint}` on
Linux; System keychain on macOS) and wired the recorder env-var
injection.

Live MITM proxy startup is currently opt-in via
`AH_IN_VM_MITM_ENABLE=1` while the SC22-D11 body stabilizes; see the
SC8 spec for the SC22-D11 follow-up.

## 3.6 Per-session ACP-wrapper subprocess

When an agent is configured as ACP-wrapped, the enrollment-agent
spawns a wrapper child (e.g. `claude-agent-acp`, `codex-acp`,
`cursor-cli --acp`) for the duration of the session. The wrapper
speaks ACP over stdio; the enrollment-agent multiplexes that into the
ACP gateway on the server (§3.1.3).

Source: `crates/ah-agents/src/acp.rs::AcpAgent` is the
`AgentExecutor` impl; `crates/ah-agents/src/acp_running_agent.rs` is
the `RunningAgent` impl that owns the wrapper child.

## 3.7 TUI dashboard process

The SC30 ratatui dashboard. Runs as a foreground process attached
to a tmux session (Part 3.8). Holds:

- A `LocalTaskManager` (local mode) or a `RpcTaskManager` /
  `RestTaskManager` (remote mode) — see §4.8.
- A `RemoteRunningAgent` against the local daemon's REST API
  (post-SC32). Whether the agent is running in-process, in a
  devcontainer, or in an LR3 VM is invisible to the TUI: the same
  `send_input` / `subscribe_events` / `stop` calls work end-to-end.

**Source.** `crates/ah-tui/`, `crates/ah-tui-multiplexer/`,
`crates/ah-cli/src/tui.rs`.

**Multiplexer detection.** `ah health`. Operation: exercised in
`just manual-test-tui` and the `manual-test-tui-remote` harness.

**Spec.** [`TUI-PRD.md`](../specs/TUI-PRD.md).

## 3.8 Multiplexer server

Whatever terminal multiplexer the TUI is configured to use (tmux,
Zellij, GNU Screen, iTerm2, Kitty, WezTerm, Ghostty, Tilix, Windows
Terminal, Vim/Emacs splits, the native `ah` multiplexer from
`crates/ah-mux-ah/`). The full list of impls is in §4.5.

The multiplexer process itself is launched by `ah tui` if not
already running; the TUI attaches its windows into it.

## 3.9 Electron main + renderer processes

The desktop GUI. `electron-app/` (Node.js + TypeScript build) plus
the SwiftUI host app at `apps/macos/AgentHarbor/`.

**Processes.**

- Electron main (`src/main/index.ts`) — window management, IPC,
  tray, custom-URL-scheme handling (`agent-harbor://`), native
  notifications.
- One or more Electron renderer processes — each loads a WebUI
  bundle.
- The unified `ah server` discovered via the PID file (Electron
  shells out to `Contents/Resources/cli/ah-<arch>` for every
  operation).
- Optional `ah-webui-subprocess` for the embedded WebUI in
  production mode.

**Backend selection.**

| Target                            | Backend                                               | Purpose                                      |
| --------------------------------- | ----------------------------------------------------- | -------------------------------------------- |
| `manual-test-electron-production` | `ah webui` (real REST + embedded WebUI)               | Production-like testing with full stack      |
| `manual-test-electron`            | Rust mock server (`ah-rest-server --bin mock_server`) | Scenario playback for deterministic behavior |
| `electron-test-integration`       | Minimal mock server (`webui/mock-server/`)            | Fast CI; HTML + `/health` endpoint only      |
| `electron-dev`                    | External server                                       | Development with hot-reload WebUI            |

**Spec.** [`Agent-Harbor-GUI.md`](../specs/Agent-Harbor-GUI.md).

## 3.10 `ah webui` standalone server mode

`ah webui` is normally a thin discover-or-spawn-then-print-URL
alias. When invoked with `--standalone` (legacy) it runs a dedicated
static-file server bundled with the WebUI; this mode is preserved
during the SC2 → SC7 deprecation window for tools that hard-coded
port 3001.

Source: `crates/ah-cli/src/webui.rs`.

## 3.11 Hot-upgrade activator

`ah daemon activate-installed-version` is a short-lived process that
swaps the active `installed-version` directory under the activation
store, signals the running daemon to re-exec itself, and waits for
the new daemon's PID file to materialize. Source:
`crates/ah-cli/src/daemon/activate.rs` + `crates/ah-activation-store/`.

It runs as a separate process during the upgrade window — between
"old daemon is stopping" and "new daemon is stable" — and exits once
the new daemon is verified.

## 3.12 ACP daemon-child mode

`ah acp server --daemon-child` runs the ACP gateway as a daemon-child
of an `ah server start` parent. Used when an operator wants the ACP
surface up but does not want the full REST + fleet QUIC server.
Source: `crates/ah-cli/src/acp.rs`.

## 3.13 Follower agent nodes

`crates/ah-followerd` runs on a follower host (a non-leader peer in a
multi-OS fleet test). The orchestrator
(`crates/ah-fleet-orchestrator`) drives it over the `FollowerProbe`
trait; impls are `MutagenFollowerProbe` (production) and
`MockFollowerProbe` (tests).

`ah-followerd`'s `ExecutionBackend` trait abstracts how it runs
commands locally on the follower.

## 3.14 `llm-api-proxy` in standalone mode

When `llm-api-proxy` is run as a standalone deployment (rather than
per-session), it serves as a shared MITM proxy multiple sessions can
route through. Source: `crates/llm-api-proxy/src/main.rs`. The
`libah-expected-events-notifier` shim (§2.8) lets external recorders
push expected-event notifications into a shared proxy.

## 3.15 `ah-background` (the Background Process, Tier 1)

The always-running, per-user process of the resident architecture
([Auto-Daemonization.md](../specs/Auto-Daemonization.md) §_Tier 1_), formerly
`ah-tier1`. It stays small (Slint, no web runtime) and starts the unified
`ah server` only on demand. It owns:

- **The tray icon** (`tray.rs`, `tray_activity.rs`, `tray_feedback.rs`,
  `activity_feed.rs`): the animated activity icon of
  [Agent-Harbor-GUI.md](../specs/Agent-Harbor-GUI.md) §_Animated Tray Icon_,
  fed from a running daemon's activity stream; tray-channel feedback requests
  and fleet machines in its menu. The GUI app has no tray of its own.
- **Global shortcuts** (`lib.rs`): the coding and chat launcher hotkeys and
  hold-to-talk.
- **The launcher** (`ui/launcher.slint`, `view_model.rs`, `mentions.rs`): a
  compact composer with Task and Chat modes, `@`/`/` sigil autocomplete and
  mention chips; submits tasks over the M12-F RPC
  (`crates/ah-background/tests/m12f_submission_rpc.rs`).
- **Voice entry** (`audio.rs`, `always_on.rs`): hold-to-talk dictation into
  the composer, and opt-in always-on listening for the leader phrase
  (`background.always-on-voice`, toggled from the tray).
- **Notifications** (`notifications.rs`): UNUserNotificationCenter on macOS,
  freedesktop/WinRT elsewhere; a click opens the request in the app.
- **Login autostart** (`autostart.rs`, over `ah_core::resident::autostart`).

On macOS it ships inside the GUI as
`Agent Harbor.app/Contents/Library/LoginItems/Agent Harbor Background Process.app`
(bundle id `com.agentharbor.AgentHarbor.BackgroundProcess`, assembled from
`crates/ah-background/macos/` by electron-builder's `afterPack.cjs` and by
`nix/macos-app.nix`). The GUI registers it for login and starts it
(`electron-app/src/main/background-process.ts`); one instance runs per user.
On Linux, `nix/linux-background.nix` builds it with GTK, fontconfig and a
pinned Skia archive. The Nix `agent-harbor` packages install it beside `ah`.
The AppImage, `.deb` and `.rpm` carry the portable form (`ah-background-portable`,
assembled by `scripts/bundle-linux-background.py`): a `resources/cli/ah-background`
launcher and its private loader and libraries in `resources/lib/ah-background/`
([Packaging.md](../specs/Packaging.md) §_Linux_ binary verification).
Product requirements: [Slint-Tier1-Launcher-PRD.md](../specs/Slint-Tier1-Launcher-PRD.md).

## 3.16 Fleet orchestrator

`ah-fleet-orchestrator` runs as a long-lived process driving a
multi-OS fleet across Linux/macOS/Windows followers. Paired with
`ah-followerd` (§3.13) and `ah-fleetctl` (the CLI controller).

## 3.17 Helper daemons supervised in the base image

The SC27/SC28 base images install supervised units for:

- `ah-bootstrap.service` (BI2 oneshot) — runs `ah server
bootstrap-from-carrier` at first boot.
- `ah-server-enrollment-agent.service` — the in-VM `ah server
enrollment-agent` (§3.2).
- `agentharborfs-daemon.service` (Family B) / NixOS module (Family A) —
  per-mount AgentHarborFS daemon (§3.3).
- `ah-imds-firewall.service` (SC13) — IMDS leak guard for cloud
  VMs.

---

# Part 4 — Extensibility traits (every multi-impl trait)

This part enumerates the extension points the codebase exposes —
every trait with multiple impls (and a few single-impl traits that
are clearly extension-shaped). For each trait: brief description,
trait file:line, list of impls with file paths, and the relevant
spec doc.

## 4.1 `VmOrchestrator` (substrate plug-in point)

The pluggable substrate layer for "where does the agent actually
execute". One trait covers VM CRUD, start/stop, mounts, snapshots,
and the SC4 additions (`finalize_as_image`, `suspend_to_image`,
`image_digest`). Per the SC4 spec review (2026-06-12) there is **no**
parallel "recipe backend" trait — recipe execution is a _driver on
top of_ `VmOrchestrator`, not a parallel hierarchy.

The SC7 ExecuteAgent dispatcher, the SC2 VM session launcher, and
the SC4 recipe driver all consume the same trait. New substrates
need only implement it; the rest of the stack does not change.

**Trait.** `crates/ah-vm/src/orchestrator.rs::VmOrchestrator`.

**Local-VM impls** (`crates/ah-vm/src/backends/`):

- `tart.rs::TartOrchestrator` — macOS native; the production path
  for macOS workstation development.
- `lima.rs::LimaOrchestrator` — macOS / Linux QEMU+Lima wrapper.
- `qemu_kvm.rs::QemuKvmOrchestrator` — Linux KVM passthrough.
- `docker.rs::DockerOrchestrator` — Docker / Podman dispatch
  (SC10 devcontainer path).
- `hyperv.rs::HyperVOrchestrator` — Windows Hyper-V.
- `utm.rs::UtmOrchestrator` — macOS UTM wrapper.
- `wsl.rs::WslOrchestrator` — Windows Subsystem for Linux.

**Mock.** `crates/ah-vm/src/mock.rs::MockVmOrchestrator` (used by
the SC4 recipe-driver tests).

**Cloud impls** (`crates/ah-cloud-vm/src/`, SC13 + SC14):

- `aws.rs::AwsEc2Orchestrator` (id `aws-ec2`).
- `gcp.rs::GcpComputeOrchestrator` (id `gcp-compute`).
- `azure.rs::AzureVmOrchestrator` (id `azure-vm`).
- `oci.rs::OciComputeOrchestrator` (id `oci-compute`).
- `hetzner.rs::HetznerCloudOrchestrator` (id `hetzner-cloud`).
- `digitalocean.rs::DigitalOceanOrchestrator` (id `digitalocean`).
- `ovh.rs::OvhCloudOrchestrator` (id `ovh-cloud`).
- `openstack.rs::OpenStackOrchestrator` (id `openstack`).
- `kubernetes.rs::KubernetesOrchestrator` (id `kube-pod`, SC14).
- `kubevirt.rs::KubeVirtOrchestrator` (id `kubevirt`, SC14).
- `nomad.rs::NomadOrchestrator` (id `nomad-job`, SC14).

All eleven cloud impls additionally implement `CloudOrchestrator`
(see §4.1.1).

**Specs.** [`Project-VM-Recipes.md`](../specs/Project-VM-Recipes.md);
[`Cloud-VM-Adapters.md`](../specs/Cloud-VM-Adapters.md) +
[`Cloud-VM-Adapters.status.md`](archive/milestone-status/Cloud-VM-Adapters.md);
[`Cloud-VM-Bootstrap-Wire.md`](../specs/Cloud-VM-Bootstrap-Wire.md).

### 4.1.1 `CloudOrchestrator` extension trait

Extends `VmOrchestrator` with cloud-specific methods
(`create_vm_with_bootstrap`, `list_regions`, `describe_quota`,
`upload_image`). The eleven cloud impls listed above all implement
it. Defined at `crates/ah-cloud-vm/src/lib.rs::CloudOrchestrator`.

## 4.2 `RunningAgent` (agent-execution plug-in point)

The SC32 unified surface for an agent process the daemon is driving.
One trait, four impls.

**Trait.** `crates/ah-running-agent/src/lib.rs::RunningAgent`.

**Impls.**

- `crates/ah-agents/src/acp_running_agent.rs::AcpRunningAgent` — owns
  an ACP-wrapper subprocess (§3.6).
- `crates/ah-agents/src/pty_running_agent.rs::PtyRunningAgent` —
  owns a PTY-recorded agent process (§3.4).
- `crates/ah-running-agent/src/remote.rs::RemoteRunningAgent` —
  proxies a remote agent via REST + SSE (the TUI's remote-mode path).
- `crates/ah-running-agent/src/mock.rs::MockRunningAgent` — test
  fixture.

Additionally `crates/ah-rest-server/src/acp_bridge_running_agent.rs::AcpBridgeRunningAgent`
adapts the ACP-gateway-side connection back into a `RunningAgent`,
closing the loop for callers that arrive over the ACP UDS.

The transport for `RemoteRunningAgent` is abstracted by
`crates/ah-running-agent/src/remote.rs::RemoteAgentTransport`.

**Spec.** [`RunningAgent.md`](../specs/RunningAgent.md).

## 4.3 `IdentityProvider` (PKI plug-in point)

The pluggable identity source for an executor enrollment. SC20-final.

**Trait.** `crates/ah-identity-provider/src/lib.rs::IdentityProvider`.

**Impls.**

- `spiffe_provider.rs::SpiffeIdentityProvider` (feature `spiffe`) —
  wraps the SPIRE Workload API `WorkloadApiClient`; auto-rotates
  SVIDs; enforces `PeerPolicy::SpiffeId`. Production default.
- `lib.rs::FilesIdentityProvider` — PEM cert + key + CA bundle on
  disk; inotify/kqueue watcher hot-reconnects on file change;
  enforces `SanAllowlist` with optional SPKI pins.
- `vault_provider.rs::VaultIdentityProvider` (feature `vault`) —
  Vault PKI's `pki/issue/<role>`; AppRole / Token / JWT / Kubernetes
  auth; HTTP client, retry, TTL-driven renewal.
- `exec_provider.rs::ExecIdentityProvider` — runs an operator-supplied
  command whose stdout contains PEM blocks; refreshes on a fixed
  interval.

`rotation.rs` provides the rotation manager that drives
`IdentityProvider::watch()` and triggers reconnects with exponential
backoff.

`crates/ah-enroll-config/src/lib.rs::IdentityProviderKind` is the
on-disk discriminator written into `enrollments.toml`.

**Spec.** [`Executor-Enrollment.md`](../specs/Executor-Enrollment.md) §§3.3-3.7;
[`Credentials-Integration-Audit.md`](../specs/Credentials-Integration-Audit.md).

## 4.4 `FsSnapshotProvider` (snapshot/branch plug-in point)

How an agent's workspace is snapshotted and branched.

**Trait.** `crates/ah-fs-snapshots-traits/src/lib.rs::FsSnapshotProvider`.

**Impls** (`crates/ah-fs-snapshots/src/`):

- `git.rs::GitProvider` — git-backed default; always available.
- `zfs.rs::ZfsProvider` — native ZFS snapshots where available.
- `zfs_stub.rs::ZfsProvider` — compile-time stub on platforms without
  ZFS.
- `btrfs.rs::BtrfsProvider` — native BtrFS snapshots where available.
- `btrfs_stub.rs::BtrfsProvider` — compile-time stub on platforms
  without BtrFS.
- `agentharborfs.rs::AgentHarborFsProvider` — CoW overlay via `agentharborfs-daemon`.
  Sub-mode selected by `AgentHarborFsMode` (§4.4.1).

Test impls:

- `crates/loop-driver-poc/src/main.rs` (PoC inline impl).
- `crates/ah-starting-point/src/test_support.rs::InMemoryStartingPointProvider`
  (not directly an `FsSnapshotProvider` but used in tests of the
  trait's consumers).

**Spec.** [`AgentHarborFS/AgentHarborFS.md`](../specs/AgentHarborFS/AgentHarborFS.md).

### 4.4.1 `AgentHarborFsMode` (AgentHarborFS transport sub-trait)

The `AgentHarborFsProvider` further dispatches through one of three
transport modes:

**Trait.** `crates/agentharborfs/src/mode.rs::AgentHarborFsMode`.

**Impls** (`crates/agentharborfs/src/modes/`):

- `fuse.rs::FuseMode` — FUSE-based mount (Linux, macOS via macFUSE).
- `fskit.rs` — macOS FSKit extension mode (zero-overhead with
  interpose).
- `winfsp.rs::WinFspMode` — Windows WinFSP-based mount.
- `interpose.rs::InterposeMode` — macOS interpose-shim mode for
  zero-overhead data plane (§2.2).

## 4.5 `Multiplexer` (TUI multiplexer plug-in point)

Terminal-multiplexer backends.

**Trait.** `crates/ah-mux-core/src/lib.rs::Multiplexer`.

**Impls** (`crates/ah-mux/src/`):

- `tmux.rs::TmuxMultiplexer` (also impls `TestMultiplexer`).
- `zellij.rs::ZellijMultiplexer` (also impls `TestMultiplexer`).
- `screen.rs::ScreenMultiplexer` (also impls `TestMultiplexer`).
- `kitty.rs::KittyMultiplexer` (also impls `TestMultiplexer`).
- `wezterm.rs::WezTermMultiplexer` (also impls `TestMultiplexer`).
- `tilix.rs::TilixMultiplexer` (also impls `TestMultiplexer`).
- `iterm2.rs::ITerm2Multiplexer`.
- `ghostty.rs::GhosttyMultiplexer`.
- `windows_terminal.rs::WindowsTerminalMultiplexer`.
- `emacs.rs::EmacsMultiplexer`.
- `vim.rs::VimMultiplexer`.
- `neovim.rs::NeovimMultiplexer`.

And the native one:

- `crates/ah-mux-ah/src/lib.rs::AhMultiplexer` — built-in
  multiplexer for users without an external one (tabs, splits, full
  vt100 emulation).

**Spec.** [`Terminal-Multiplexers/TUI-Multiplexers-Overview.md`](../specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md).

## 4.6 `LocalServices` (in-VM service plug-in point)

The set of services the host server can pull-RPC into on an
executor. Implemented by every executor host (today only the in-VM
flavour exists, but the trait is shaped so a hypothetical
multi-tenant cluster-side executor could re-implement it).

**Trait.** `crates/ah-cli/src/server/pull_rpc_dispatcher.rs::LocalServices`.

**Impls.**

- `crates/ah-cli/src/server/in_vm_local_services.rs::InVmLocalServices`
  — production. Spawns agents, drives the recorder, mediates the
  AgentHarborFS session for SC31 snapshot-on-write, services the nine
  pull-RPC methods listed in §3.2.3.

Tests inject a `MockLocalServices` inline in
`crates/ah-cli/tests/sc9_session_diff_forwarding.rs` and the SC10
devcontainer-routing test (`crates/ah-cli/tests/sc10_devcontainer_routing.rs`).

## 4.7 `ExecutorPullClient` + `ExecutorSessionRouter`

The seam between the REST handlers and the fleet QUIC channel: how
the server forwards `PullRpcRequest`s to the right executor.

**Traits.** `crates/ah-rest-server/src/executor_routing.rs`:

- `ExecutorPullClient` — the per-connection client interface.
- `ExecutorSessionRouter` — the session-id → executor-connection
  routing table.

**Impls.**

- `executor_routing.rs::QuicPullClient` — production; wraps a QUIC
  bidi stream.
- `executor_routing.rs::StaticExecutorRouter` — production; maps
  session ids to executor connections at `ExecuteAgent` dispatch
  time.

Test stubs inline in `crates/ah-rest-server/tests/executor_activation.rs`,
`tests/session_diff_executor_routing.rs`, and
`tests/branch_file_executor_routing.rs`.

## 4.8 `TaskManager` (task-management plug-in point)

How the CLI / TUI / Electron client materializes a task and listens
to its events.

**Trait.** `crates/ah-core/src/task_manager.rs::TaskManager`.

**Impls.**

- `crates/ah-core/src/local_task_manager.rs::GenericLocalTaskManager`
  — talks to the local server (post-SC2 via REST; the legacy
  direct-SQLite path is being phased out).
- `crates/ah-core/src/rest_task_manager.rs::GenericRestTaskManager<C>`
  — REST-backed implementation parameterized over the
  `RestApiClient` trait.
- `crates/ah-daemon/src/rpc/client.rs::RpcTaskManager` — speaks the
  control-socket RPC.
- `crates/ah-tui/src/acp_client.rs::NullTaskManager` and
  `crates/ah-cli/src/tui.rs::NullTaskManager` — no-op placeholders
  for modes that don't need it.
- `crates/ah-rest-mock-client/src/lib.rs` — mock REST client used
  to construct a `GenericRestTaskManager` for tests.

Test-only impls (in `crates/ah-tui/tests/`, `crates/ah-cli/tests/`,
`crates/ah-background/tests/m12f_submission_rpc.rs`): recording /
capturing / closing / completing variants.

## 4.9 `AgentExecutor` (per-agent binary plug-in point)

How `ah` invokes a specific third-party agent binary.

**Trait.** `crates/ah-agents/src/traits.rs::AgentExecutor`.

**Impls** (`crates/ah-agents/src/`):

- `claude.rs::ClaudeAgent` — Anthropic Claude Code CLI.
- `codex.rs::CodexAgent` — OpenAI Codex.
- `cursor.rs::CursorAgent` — Cursor CLI.
- `gemini.rs::GeminiAgent` — Google Gemini CLI.
- `goose/mod.rs::GooseAgent` — Block Goose.
- `amp.rs::AmpAgent` — Sourcegraph Amp.
- `opencode.rs::OpenCode` — OpenCode.
- `qwen.rs::QwenAgent` — Qwen Code.
- `copilot.rs::CopilotAgent` — GitHub Copilot CLI.
- `acp.rs::AcpAgent` — generic ACP-wrapper for any
  agent-client-protocol-compliant agent.

Auxiliary catalog: `crates/ah-core/src/agent_executor.rs` provides
the runtime resolver (`ah_full_path`, agent enumeration) consumed by
the direct launchers.

**Specs.** Per-agent docs under
[`specs/3rd-Party-Agents/`](../specs/3rd-Party-Agents/).

## 4.10 `VmSessionLauncher` (sandbox-launch plug-in point)

How a new session's VM/container is launched and the BI1
`BootstrapPayload` delivered into it.

**Trait.** `crates/ah-rest-server/src/vm_session_launcher.rs::VmSessionLauncher`.

**Impls.**

- `crates/ah-cli/src/agent/vm_session_launcher.rs::TartVmSessionLauncher`
  — production for the macOS Tart substrate.
- `crates/ah-cli/src/agent/devcontainer_session_launcher.rs::DevcontainerSessionLauncher`
  — Docker / Podman; builds the BI1 `BootstrapPayload`,
  base64-encodes it, runs `docker run -e
AH_BOOTSTRAP_PAYLOAD_BASE64=…`.
- `crates/ah-cli/src/agent/devcontainer_session_launcher.rs::RoutingVmSessionLauncher`
  — selects between the substrate-specific launchers at runtime
  based on session configuration.
- `crates/ah-rest-server/src/vm_session_launcher.rs::UnconfiguredVmSessionLauncher`
  — default; refuses to launch and returns a configuration error.
- `crates/ah-rest-server/src/vm_session_launcher.rs::StubVmSessionLauncher`
  — test stub.

Cloud launches are dispatched through the per-cloud `CloudOrchestrator`
adapters (§4.1.1), not through `VmSessionLauncher`.

## 4.11 `SessionStore` (session persistence plug-in point)

How the REST server persists session state.

**Trait.** `crates/ah-rest-server/src/models.rs::SessionStore`.

**Impls.**

- `models.rs::InMemorySessionStore` — in-memory (tests, ephemeral).
- `models.rs::DatabaseSessionStore` — production; SQLite-backed.
- `mock_control_store.rs::MockControlSessionStore` — scenario-driven
  store used by `mock_server.rs` and the Electron test harness.

## 4.12 `CloudCredentials` chain (auth-discovery plug-in point)

How each cloud adapter pulls its API credentials. Each adapter pulls
from one of three sources in priority order: environment variables →
credential files → instance metadata.

**Trait.** `crates/ah-cloud-vm/src/creds.rs::CloudCredentials`.
The discriminator is `CredentialSource { Env, File,
InstanceMetadata, Auto }`. The trait is per-cloud-adapter
(`AwsCredentials`, `GcpCredentials`, …); each adapter's
implementation in its respective `src/<cloud>.rs` covers the three
sources. Additional sources discussed in the SC20 spec —
`ImpersonateServiceAccount`, `Vault`, `OidcWorkloadIdentity` — are
follow-up items tracked in
[`Credentials-Integration-Audit.md` §§2-3](../specs/Credentials-Integration-Audit.md#2-authn-surfaces).

**Spec.** [`Credentials-Integration-Audit.md`](../specs/Credentials-Integration-Audit.md);
[`Credentials-Integration-Guide.md`](../specs/Credentials-Integration-Guide.md).

## 4.13 `AhrUploader` (upstream AHR push)

The streaming uploader for AHR frames.

**Source.** `crates/ah-daemon/src/uploader.rs::AhrUploader`. Single
concrete impl in production; replay/mock paths use the same struct
configured against a test-controlled HTTP sink. Batches
`EncodedFrame`s, POSTs to
`/api/v1/sessions/{id}/recording/append` with exponential-backoff
retry, writes `.uploaded` sidecar markers so a restart resumes from
the last acknowledged sequence.

## 4.14 `ServiceActivator` (LR1 service-activation plug-in point)

Per-OS service activator the executor + server use to bring up
supervised units on demand.

**Trait.** `crates/ah-rest-server/src/service_activator.rs::ServiceActivator`.

**Production impls** (`crates/ah-cli/src/server/service_activator.rs`):

- `LinuxSystemdActivator` — `systemctl start <service>` (user-mode
  if non-root, system-mode otherwise).
- `MacosLaunchdActivator` — `launchctl kickstart`.
- `WindowsScmActivator` — Windows SCM bindings.

**Test impls** (`crates/ah-rest-server/src/service_activator.rs`):

- `NullActivator` — no-op.
- `MockActivator` — records calls for assertion.

## 4.15 `PermBackend` (M11 perm-setup plug-in point)

The seam in the M11 §2.3.1 permissions setup that controls how the
enrollment-agent creates Unix groups / sets ACLs on its IPC sockets.

**Trait.** `crates/ah-cli/src/server/perm_setup.rs::PermBackend`.

**Impls.**

- `perm_setup.rs::LiveFsBackend` — production; touches the
  filesystem.
- `perm_setup.rs::RecordingPermBackend` — test backend that records
  intent without touching the filesystem.

## 4.16 `SnapshotTrigger` (SC31 snapshot-on-write)

The seam that the SC17 command-trace shim handler calls into when a
`FileWritten` event arrives, asking the in-VM AgentHarborFS session to
capture a CoW snapshot.

**Trait.** `crates/ah-cli/src/server/in_vm_local_services.rs::SnapshotTrigger`.

**Impl.** `in_vm_local_services.rs::AgentHarborFsSnapshotTrigger` (single
production impl; the test path uses a closure-backed trigger inline).

## 4.17 `SandboxProvider` (per-OS sandbox plug-in point)

Per-OS sandbox engine.

**Trait.** `crates/ah-sandbox/src/lib.rs::SandboxProvider`.

**Impls.**

- Linux has no `SandboxProvider` impl. Its engine is the native
  `crates/sandbox-core` (namespaces + mount sealing + cgroups v2 +
  seccomp, no external sandbox binary), which `ah sandbox`
  (`crates/ah-cli/src/sandbox.rs::create_sandbox`) and `sbx-helper`
  drive directly; see `specs/Sandboxing/Local-Sandboxing-on-Linux.md`.
- `crates/ah-sandbox-windows/src/lib.rs::WindowsSandboxProvider` —
  AppContainer + DLL interposition (via §2.3).
- macOS has no `SandboxProvider` impl either: `crates/ah-sandbox-macos/`
  (Seatbelt SBPL profile builder + libsandbox FFI) is driven directly by
  `ah sandbox` and the agent launchers.

`ah_sandbox::default_provider` returns `NoAvailableProvider` on every
platform until the providers are integrated behind it.

**Related seam: `SandboxProvisioner`** (delegated agent sessions).
`crates/ah-delegated-agent-session/src/sandbox.rs::SandboxProvisioner`
provisions, re-admits after a restart (`adopt`) and tears down the
per-session sandboxes of the Delegated Agent Layer.

- `sandbox.rs::LinuxSandboxProvisioner` — the Linux implementation
  (not yet constructed by the REST server, which boots without a
  session runtime); maps the
  session's sandbox profile to a `sandbox_core::SessionSandbox`
  (read-only root, workspace as the only writable path, isolated
  network with a hosts-only name allowlist, deny-risky seccomp).
- `sandbox.rs::StubSandboxProvisioner` — tests.

## 4.18 `RemoteExecutor` (SSH plug-in point)

Reusable SSH execution abstraction for fleet / VM provisioning.

**Trait.** `crates/ah-remote-exec/src/executor.rs::RemoteExecutor`.

**Impls.**

- `crates/ah-remote-exec/src/ssh.rs::SshRemoteExecutor` — production.
- `crates/ah-remote-exec/src/mock.rs::MockRemoteExecutor` — tests.

## 4.19 `RemoteTransport` (executor-provisioning transport)

How `ah executor` provisions a new host.

**Trait.** `crates/ah-cli/src/executor/provision.rs::RemoteTransport`.

**Impls.**

- `provision.rs::SshTransport` — Unix targets.
- `provision.rs::WinRmTransport` — Windows targets.

## 4.20 `Connector` (enrollment-pool connection factory)

How the enrollment pool dials the fleet QUIC endpoint of a server
when (re)connecting an enrollment.

**Trait.** `crates/ah-cli/src/server/enrollment_pool.rs::Connector`.

**Impls.**

- `enrollment_pool.rs::ProductionConnector` — production; wires up
  QUIC + the per-enrollment `IdentityProvider`.
- `crates/ah-cli/tests/enrollment_daemon_reconnect.rs::TestConnector`.
- `crates/ah-cli/tests/enrollment_pool_multiplexer.rs::TestConnector`.

## 4.21 `Renderer` (cloud bootstrap payload renderer)

How a `BootstrapPayload` is rendered into a specific cloud's
first-boot carrier shape.

**Trait.** `crates/ah-cloud-bootstrap/src/lib.rs::Renderer`.

**Impls** (`crates/ah-cloud-bootstrap/src/adapters.rs`):

- `UserDataRenderer` — generic `user-data` field (AWS / GCP / Azure
  / DO / Hetzner / OVH).
- `NocloudIsoRenderer` — cloud-init NoCloud datasource ISO.
- `SharedFolderRenderer` — for hypervisor shares (used by Tart).
- `FwCfgRenderer` — QEMU fw_cfg.
- `KubeVirtRenderer` — KubeVirt cloud-init Secret reference.

## 4.22 `StartingPointProvider` (Layer-4 starting-point plug-in)

How a session's Layer-4 starting point is materialized.

**Trait.** `crates/ah-starting-point/src/provider.rs::StartingPointProvider`.

**Impls.**

- `crates/ah-starting-point/src/vm_provider.rs::VmStartingPointProvider`
  — production; runs `ah vm starting-point`.
- `crates/ah-starting-point/src/host_fs.rs::HostFsStartingPointProvider`
  — host-fs path; copies/links files into a target directory.
- `crates/ah-starting-point/src/test_support.rs::InMemoryStartingPointProvider`
  — in-memory test fixture.
- `crates/ah-starting-point/src/stub_provider.rs` — stub for compile-
  time absent platforms.

The `BuildRunner` trait in `vm_provider.rs` parameterizes the
build-tool dispatch.

## 4.23 `ContainerLifecycle` (devcontainer lifecycle)

How a devcontainer lifecycle (build → start → stop → destroy) is
driven.

**Trait.** `crates/ah-container-runtime/src/lifecycle.rs::ContainerLifecycle`.

Production impl in `crates/ah-container-runtime`; test impls in the
corresponding test suite.

## 4.24 `Probe` (feature-detection plug-in point)

The feature-detection probes that populate the executor's capability
manifest.

**Trait.** `crates/ah-executor-features/src/probes/mod.rs::Probe`.

**Impls** (`crates/ah-executor-features/src/probes/`):

- `container.rs`: `DockerProbe`, `PodmanProbe`, `GvisorProbe`.
- `browser.rs::BrowserAutomationProbe`.
- `network.rs`: `NetworkEgressPublicProbe`, `NetworkPortForwardProbe`.
- `gpu.rs`: `GpuCudaProbe`, `GpuRocmProbe`, `GpuMetalProbe`.

Plus the runtime probes:

- `crates/ah-hang-diag/src/runtime/python.rs::PythonProbe`.
- `crates/ah-hang-diag/src/runtime/jvm.rs::JvmProbe`.
- `crates/ah-hang-diag/src/runtime/nodejs.rs::NodeJsProbe`.

## 4.25 `Backstore` + `StorageBackend` (AgentHarborFS storage)

How AgentHarborFS persists data.

**Traits.** `crates/agentharborfs-core/src/types.rs::Backstore`,
`crates/agentharborfs-core/src/storage.rs::StorageBackend`.

**Backstore impls.**

- `crates/agentharborfs-core/src/storage.rs::InMemoryBackstore`.
- `crates/agentharborfs-core/src/storage.rs::HostFsBackstore`.
- `crates/agentharborfs-backstore-macos/src/lib.rs::RealBackstore` (APFS).
- `crates/agentharborfs-backstore-macos/src/lib.rs::MockApfsBackstore`.
- `crates/ah-fs-snapshots-daemon/src/types.rs::AgentHarborFsFuseBackstore`.

**StorageBackend impls.**

- `crates/agentharborfs-core/src/testing/mock_storage.rs::MockStorageBackend`
  (tests).

## 4.26 `LowerFs` (AgentHarborFS overlay lower layer)

**Trait.** `crates/agentharborfs-core/src/types.rs::LowerFs`.

**Impls.**

- `crates/agentharborfs-core/src/overlay.rs::HostLowerFs` — production.

## 4.27 `BlobStore` (AgentHarborFS CAS)

Content-addressed blob storage.

**Trait.** `crates/agentharborfs-cas/src/lib.rs::BlobStore`.

**Impls.**

- `crates/agentharborfs-cas/src/lib.rs::DiskBlobStore`.

## 4.28 `CookieReader` + `CookieWriter` (browser-credentials migration)

**Traits.** `crates/browser-credentials-migration/src/lib.rs`.

**Impls.**

- `chromium.rs` — Chromium / Chrome / Edge / Brave / Vivaldi.
- `firefox.rs` — Firefox / forks.

## 4.29 Chat bot client traits

Each chat surface has its own ApiClient trait and inbound dispatcher
trait. The list is:

- `crates/ah-bot-manager/src/adapters/whatsapp/client.rs::WhatsAppApiClient`.
- `crates/ah-bot-manager/src/adapters/email/client.rs::EmailApiClient`.
- `crates/ah-bot-manager/src/adapters/matrix/client.rs::MatrixApiClient`.
- `crates/ah-bot-manager/src/adapters/slack/client.rs::SlackApiClient`.
- `crates/ah-bot-manager/src/adapters/zulip/client.rs::ZulipApiClient`.
- `crates/ah-bot-manager/src/adapters/irc/client.rs::IrcApiClient`.
- `crates/ah-bot-manager/src/adapters/github/client.rs::GitHubApiClient`.
- `crates/ah-bot-manager/src/adapters/linear/client.rs::LinearApiClient`.
- `crates/ah-bot-manager/src/adapters/gitlab/client.rs::GitLabApiClient`.
- `crates/ah-bot-manager/src/telegram_api.rs::TelegramApiClient`.

Inbound dispatchers in `crates/ah-rest-server/src/<chat>_inbound.rs`
(`whatsapp_inbound`, `slack_inbound`, `email_inbound`,
`matrix_inbound`, `zulip_inbound`, `irc_inbound`, `gitlab_inbound`,
`github_inbound`, `linear_inbound`, `channel_inbound`).

Per-adapter docs under
[`Agent-Messaging-and-Presence-Adapters.md`](../specs/Agent-Messaging-and-Presence-Adapters.md)
and [`Bluesky-Channel.milestones.org`](../milestones/Bluesky-Channel.milestones.org).

## 4.30 Voice / ASR / TTS / VAD

The pluggable voice stack — backends for speech-to-text,
text-to-speech, voice-activity detection, and the orchestrating
pipeline.

**Traits.** `crates/ah-voice/src/backend.rs` defines `AsrBackend`,
`StreamingAsrBackend`, `AsrStream`, `TtsBackend`, `VadBackend`,
`VadStream`, `VoicePipeline`.

**`AsrBackend` impls.**

- `crates/ah-voice/src/whisper_local.rs::WhisperLocalProvider` —
  local Whisper (CPU/GPU).
- `crates/ah-voice/src/sherpa_onnx_streaming.rs::SherpaOnnxStreamingAsrBackend`
  — streaming Sherpa-ONNX.
- `crates/ah-voice/src/sherpa_onnx_offline.rs::SherpaOnnxOfflineTransducerAsrBackend`
  — offline Sherpa-ONNX transducer.
- `crates/ah-voice/src/fixtures.rs::FixtureAsrBackend` — test
  fixture.

**`TtsBackend` impls.**

- `crates/ah-voice/src/tts.rs::SystemTtsBackend` — OS-native TTS.
- `crates/ah-voice/src/tts.rs::PiperTtsBackend` — Piper TTS.
- `crates/ah-voice/src/sherpa_onnx_tts.rs::SherpaOnnxTtsBackend` —
  Sherpa-ONNX TTS.
- `crates/ah-voice/src/fixtures.rs::FixtureTtsBackend` — test
  fixture.

**`VadBackend` impls.**

- `crates/ah-voice/src/vad.rs::ThresholdVadBackend` — simple
  threshold-based VAD.
- `crates/ah-voice/src/vad.rs::OnnxVadBackend` — ONNX-model VAD.
- `crates/ah-voice/src/fixtures.rs::FixtureVadBackend` — test
  fixture.

**`AudioCaptureBackend` impls** (`crates/ah-voice/src/capture.rs`):
`AudioRecorder` (production); `FakeAudioCaptureBackend` (tests).

**`TranscriptionProvider` impls.**
`whisper_local.rs::WhisperLocalProvider`;
`crates/ah-rest-server/src/handlers/voice.rs::EnvFixtureProvider`
(tests).

**`VoicePipeline` impl.**
`crates/ah-voice/src/pipeline.rs::BackendVoicePipeline` (the
single production impl that wires capture → VAD → ASR → response
handling → TTS together).

**Specs.** [`Voice-Backend-System.md`](../specs/Voice-Backend-System.md);
[`Voice-Channel.md`](../specs/Voice-Channel.md);
[`Voice-Local-Backends.status.md`](archive/milestone-status/Voice-Local-Backends.md).

## 4.31 Hang-diagnostics classifiers

`crates/ah-hang-diag/src/traits.rs::Classifier` (and the
`ClassifierExt` extension). Impls under
`crates/ah-hang-diag/src/runtime/` and `network/`.

## 4.32 SSH bridge

`crates/ah-ssh-bridge/src/lib.rs` defines `SshSession`, `SshBridge`,
`TunnelStream` for the executor-side SSH bridging used by the
remote-build / mutagen-sync stack.

## 4.33 (moved)

The original §4.33 "Other notable traits" prose has been moved to
§4.49 at the end of Part 4. The numbering jumps below — §4.34
onward — were added by SC35 to close gaps the original audit
missed.

## 4.34 `CloudProviderAdapter` (cloud-managed agent web-service plug-in)

The plug-in point for cloud-managed coding-agent web services that
AH drives via browser automation (no API; AH posts tasks by
controlling a logged-in browser session against the vendor's web
UI). Distinct from §4.1.1 `CloudOrchestrator`, which provisions
raw VM substrates.

**Trait.** `crates/cloud-providers/src/types.rs::CloudProviderAdapter`.

**Impls** (`crates/cloud-providers/src/`):

- `codex.rs::CodexAdapter` (id `cloud-codex`) — OpenAI Codex
  (ChatGPT); matches `chatgpt.com`, `*.openai.com`; start URL
  `https://chatgpt.com/`.
- `copilot.rs::CopilotAdapter` (id `cloud-copilot`) — GitHub
  Copilot; matches `github.com`, `copilot.github.com`,
  `copilot.new`; start URL `https://github.com/copilot`.
- `cursor.rs::CursorClaudeAdapter` (id `cloud-cursor`) — Cursor
  (Claude); matches `cursor.sh`, `claude.ai`; start URL
  `https://cursor.sh/`.
- `jules.rs::GoogleJulesAdapter` (id `cloud-jules`) — Google
  Jules; matches `jules.google`, `ai.google`; start URL
  `https://jules.google.com/`.

The `ProviderRegistry::with_defaults()` (same file) registers all
four; `detect(LoginSelector)` returns the matches for an origin
and `get(id)` looks up by stable id. Each adapter also maps
browser-driver `DriverEvent`s into `ProviderEvent { Stage |
Stream | Result }` via `decode_provider_event`. The [Cloud Sessions plan](../milestones/2026-11-19-Cloud-Sessions.milestones.org) tracks current work. The archive retains the [provider records](archive/milestone-status/Cloud-Providers/) and the [cloud automation record](archive/milestone-status/Cloud-Automation.md).

## 4.35 `EditorHost` (IDE E2E harness plug-in)

The cross-editor control-plane abstraction the IDE E2E harness
uses to drive terminal-rendered editor sidebars during scenario
tests. Implementations are editor-specific: they translate
high-level commands into editor-native input (keystrokes,
`--remote-expr`, RPC), evaluate JSON over the editor's
side-channel, and expose the parsed vt100 screen for assertions.

**Trait.** `tests/ide-e2e/harness/src/host/editor_host.rs::EditorHost`.

**Impls.**

- `tests/ide-e2e/harness/tests/page_object_support/mod.rs::RealPanelHost`
  — the production harness host; configurable for Emacs or
  Neovim via the internal `EditorKind` enum
  (`RealPanelHost::emacs(...)`, `RealPanelHost::neovim(...)`).
  Drives the actual editor process and pulls the side-panel
  state via editor-specific runners (`run_emacs_side_panel_state`
  / `run_neovim_side_panel_state`).
- `tests/ide-e2e/vim/tests/support/vim9_host.rs::Vim9Host` — the
  Vim 9 fallback host; uses terminal input + `--remote-expr` as
  the side channel (paired with the Vim 9 fallback design at
  `ide-plugins/nvim/plugin/agent_harbor.vim`).
- `tests/ide-e2e/harness/tests/m1_verification.rs::MockEditorHost`
  — in-test mock, used by the harness's own unit tests.

VS Code is not driven via `EditorHost` — the VS Code WDIO
harness lives separately under `ide-plugins/vscode/test/wdio/`
because only WDIO + `wdio-vscode-service` can step into VS
Code's deeply nested webview iframes (see §1.5.1 and
[`Repository-Layout.md` §IDE plugins structure](../specs/Repository-Layout.md)).

Page-object helpers consuming `&mut dyn EditorHost` live in
`tests/ide-e2e/harness/src/page_objects/mod.rs` (sidebar,
activity-card timeline, task-entry view, reply overlay,
notifications, etc.).

Spec.
[`specs/Editor-Support/Editor-Support.md`](../specs/Editor-Support/Editor-Support.md).

## 4.36 `Convertible` (LLM-API proxy request/response translation)

The trait the LLM-API proxy MITM uses to translate requests and
responses between provider wire formats. The proxy can present a
single canonical client-facing format while routing to providers
that expect a different one — the heart of the cross-provider
substitution story in
[`LLM-API-Proxy-MITM.status.md`](archive/milestone-status/LLM-API-Proxy-MITM.md).

**Trait.** `crates/llm-api-proxy/src/converters/mod.rs::Convertible`

- the `ApiFormat { OpenAI, OpenAIResponses, Anthropic }`
  discriminator.

**Concrete converters** (`crates/llm-api-proxy/src/converters/`,
six pairwise directions over the three formats):

- `openai_to_anthropic.rs` — OpenAI Chat Completions → Anthropic
  Messages (request, response, streaming chunk).
- `anthropic_to_openai.rs` — Anthropic Messages → OpenAI Chat
  Completions (request, response, streaming chunk).
- `chat_to_responses.rs` — OpenAI Chat Completions → OpenAI
  Responses API (request, response, streaming chunk).
- `responses_to_chat.rs` — OpenAI Responses API → OpenAI Chat
  Completions (request, response, streaming chunk).
- `anthropic_to_responses.rs` — Anthropic Messages → OpenAI
  Responses API (request, response, streaming chunk).
- `responses_to_anthropic.rs` — OpenAI Responses API → Anthropic
  Messages (request, response, streaming chunk).

Each converter exposes `convert_request`, `convert_response`, and
(for the streaming path) `convert_stream_chunk`; the public
re-exports live on `mod.rs` and the `mod.rs::streaming`
sub-module. Translation helpers shared across converters live in
`crates/llm-api-proxy/src/translation_common/`.

Golden tests and matrix coverage:
`crates/llm-api-proxy/src/converters/tests/{request_translation,response_translation,responses_translation,streaming_translation,golden_tests}.rs`.

The MITM that consumes the converters lives at
`crates/llm-api-proxy/src/mitm.rs`; the routing layer that picks
an `ApiFormat` per upstream lives at
`crates/llm-api-proxy/src/routing/`.

Subscription-mode bridges (ChatGPT-subscription, Claude.ai-
subscription) are tracked separately in the proxy's
subscription mode
(`crates/llm-api-proxy/src/subscription_mode.rs`) and the browser
backend (`crates/llm-api-proxy/src/browser_backend.rs`). They
re-use the same `Convertible` matrix for the parts of the wire
that overlap with the public APIs.

## 4.37 `TestMultiplexer` (test-mode multiplexer plug-in)

The test-lifecycle counterpart to §4.5 `Multiplexer`. Where
`Multiplexer` is the production interface for opening windows /
splits / panes, `TestMultiplexer` is the seam integration tests
use to create and tear down isolated multiplexer sessions — and
to expose the env vars (`TMUX`, `STY`, `KITTY_LISTEN_ON`,
`WEZTERM_PANE`, …) the corresponding `Multiplexer` impl needs to
attach to the just-created session.

**Trait.** `crates/ah-mux-core/src/lib.rs::TestMultiplexer`.

**Impls** (`crates/ah-mux/src/`, all of which also implement
`Multiplexer`):

- `tmux.rs::TmuxMultiplexer`.
- `zellij.rs::ZellijMultiplexer`.
- `screen.rs::ScreenMultiplexer`.
- `kitty.rs::KittyMultiplexer`.
- `wezterm.rs::WezTermMultiplexer`.
- `tilix.rs::TilixMultiplexer`.

The remaining `Multiplexer` impls from §4.5 (`iterm2`, `ghostty`,
`windows_terminal`, `emacs`, `vim`, `neovim`,
`crates/ah-mux-ah/src/lib.rs::AhMultiplexer`) intentionally do
not implement `TestMultiplexer` — the integration test suite
covers them through the editor harnesses (§4.35) or via the
native multiplexer's own test surface.

## 4.38 `AgentOutputMatcher` + `SessionFileWatcher` (per-agent observers)

Per-agent pattern matchers for terminal output and session-file
parsers — the two halves of how AH locates tool-execution
boundaries, agent messages, and snapshot-indicator positions for
each third-party agent CLI. Without these, the SC31 snapshot-on-
write trigger (§4.16) and the activity-card timeline would not
know where one tool call ends and the next begins.

### 4.38.1 `AgentOutputMatcher` (terminal-line pattern matcher)

**Trait.** `crates/ah-agents/src/output_matchers/mod.rs::AgentOutputMatcher`.

**Impls** (`crates/ah-agents/src/output_matchers/`):

- `claude_code.rs::ClaudeCodeOutputMatcher` — Claude Code's `⏺`
  / `✦ Tool(...)` / `✓` patterns.
- `codex.rs::CodexOutputMatcher` — Codex's `shell> …` pattern.
- `opencode.rs::OpenCodeOutputMatcher` — OpenCode tool-call
  patterns.
- `goose.rs::GooseOutputMatcher` — Goose `developer__shell:` and
  related patterns.
- `crates/ah-agents/src/message_detector.rs::NullOutputMatcher` —
  no-op default for agents without a custom matcher.

### 4.38.2 `SessionFileWatcher` (per-agent session-file parser)

**Trait.** `crates/ah-agents/src/session_watchers/mod.rs::SessionFileWatcher`.

**Impls** (`crates/ah-agents/src/session_watchers/`):

- `claude_code.rs::ClaudeCodeSessionWatcher` —
  `~/.claude/projects/<encoded-path>/<session-id>.jsonl`.
- `codex.rs::CodexSessionWatcher` —
  `~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl`.
- `goose.rs::GooseSessionWatcher` —
  `~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl`.
- `opencode.rs::OpenCodeSessionWatcher` — OpenCode session file
  format.

Both traits are extension-shaped: adding a new third-party agent
(§4.9) typically requires adding a matching `AgentOutputMatcher`
and `SessionFileWatcher`. Per-agent docs under
[`specs/3rd-Party-Agents/`](../specs/3rd-Party-Agents/).

## 4.39 `CredentialAcquirer` (per-agent login flow)

How `ah` drives the interactive login flow for a third-party
agent CLI to capture its credentials, then extracts the resulting
payload as a JSON key-value map.

**Trait.** `crates/ah-agents/src/credential_acquisition.rs::CredentialAcquirer`.

**Impls** (one per agent that supports interactive login,
`crates/ah-agents/src/`):

- `claude.rs::ClaudeAgent`.
- `cursor.rs::CursorAgent`.
- `codex.rs::CodexAgent`.
- `gemini.rs::GeminiAgent`.

Test fixture: `crates/ah-cli/tests/credentials_acquisition.rs::FixtureAcquirer`.

The same agents also implement `AgentExecutor` (§4.9); the two
traits are sibling capabilities on the agent type. Credentials
captured here flow through the shared credential store consumed
by §4.12 `CloudCredentials` and the SC20 enrollment chain.

Spec.
[`Credentials-Integration-Audit.md`](../specs/Credentials-Integration-Audit.md).

## 4.40 `ProvisionStep` (executor provisioning pipeline plug-in)

The composable, idempotent provisioning steps that `ah executor
provision` runs against a freshly-spun host to bring it up to AH
follower / enrollment readiness. Each step does a precondition
check, conditional execution, then verification — so the
pipeline is safe to re-run.

**Trait.** `crates/ah-vm-provision/src/step.rs::ProvisionStep`.

**Impls** (`crates/ah-vm-provision/src/steps/`):

- `os_detection.rs::OsDetectionStep` — detect host OS / arch.
- `build_prereqs.rs::BuildPrerequisitesStep` — install build
  prereqs.
- `ssh_key_setup.rs::SshKeySetupStep` — install operator SSH
  keys.
- `nix_install.rs::NixInstallStep` — install Nix.
- `zfs_setup.rs::ZfsSetupStep` — provision ZFS pool / dataset
  for §4.4 `ZfsProvider`.
- `workspace_setup.rs::WorkspaceSetupStep` — create the AH
  workspace directories.
- `follower_install.rs::FollowerInstallStep` — install the
  `ah-followerd` binary + service unit.
- `fleet_enroll.rs::FleetEnrollStep` — perform the SC20 fleet
  enrollment dance.

The driving pipeline lives at
`crates/ah-vm-provision/src/lib.rs`; consumed by
`crates/ah-cli/src/executor/provision.rs` via §4.19
`RemoteTransport`. Adding a new prereq is a one-step addition.

## 4.41 `NotificationRouter` + `Sink` (notification routing)

The notification-routing subsystem fans events out to a
configurable set of delivery sinks per the routing spec. The
router resolves a notification's route and delegates delivery
to one or more sinks; each sink owns a transport-specific
protocol.

**Traits.**

- `crates/ah-notification-routing/src/router.rs::NotificationRouter`
  — the router contract.
- `crates/ah-notification-routing/src/sink.rs::Sink` — the
  pluggable delivery sink.

**`NotificationRouter` impls.**
`router.rs::BasicNotificationRouter` (production); test mocks
inline in
`crates/ah-notification-routing/src/request_attention.rs::MockNotificationRouter`,
`crates/ah-manager-agent/tests/registry_integration.rs::NoopRouter`,
and similar.

**`Sink` impls** (`crates/ah-notification-routing/src/sinks/`):

- `webui_inbox.rs::WebUiInboxSink` — the WebUI inbox sink
  (default; A.2 deliverable).
- `chat_session.rs::ChatSessionSink` — dispatches into a chat
  surface (per §4.29 chat clients) via
  `chat_session_dispatch.rs::ChatSessionDispatch` (impls:
  `ProductionChatSessionDispatch`, `TestChatSessionDispatch`).
- `email.rs::EmailSink` — outbound email via
  `email_dispatch.rs::EmailSendDispatch` (impls:
  `ProductionEmailDispatch`, `TestEmailDispatch`).
- `sms.rs::SmsSink` — SMS via the `SmsProvider` trait (impls
  `crates/ah-notification-routing/src/sinks/sms/twilio.rs::TwilioProvider`,
  `test_provider.rs::TestSmsProvider`).
- `webhook.rs::WebhookSink` — generic outbound webhook.

Supporting traits: `request_attention.rs::DesktopHandoffUrlResolver`,
`SessionTtlGuard`.

Spec.
[`Notification-Routing.md`](../specs/Notification-Routing.md).

## 4.42 `ConversationalChannel` + `BotWorkerFactory` (chat adapter runtime)

The runtime counterparts to the per-platform chat clients
already inventoried in §4.29. `ConversationalChannel` is the
network-agnostic surface every chat adapter implements; the
dispatcher consumes it (and only it) once an adapter has been
chosen. `BotWorkerFactory` is the seam the supervisor uses to
spawn per-channel bot workers — adding a new chat surface
typically requires both a new chat client (§4.29), an inbound
dispatcher (§4.29), a `ConversationalChannel` impl, and the
supervisor wiring.

**Traits.**
`crates/ah-bot-manager/src/conversational_channel.rs::ConversationalChannel`;
`crates/ah-bot-manager/src/supervisor.rs::BotWorkerFactory`.

**`ConversationalChannel` impls** (production + mock pairs in
`crates/ah-bot-manager/src/adapters/<chat>/client.rs`): WhatsApp,
Email (`RealEmailApiClient`, `MailpitHttpEmailApiClient` for
local testing), Matrix, Slack, Zulip, IRC, GitHub, Linear,
GitLab. Each `Real*Client` is also the corresponding §4.29
`*ApiClient` impl.

**`BotWorkerFactory` impl.**
`crates/ah-rest-server/src/bot_supervisor.rs::DispatcherBotFactory`
(production). Plus the `RecordingFactory` test fixture inline in
`crates/ah-bot-manager/src/supervisor.rs`.

Spec.
[`Agent-Messaging-and-Presence-Adapters.md`](../specs/Agent-Messaging-and-Presence-Adapters.md);
the per-platform `*-Chat.milestones.org` files under
`specs/`.

## 4.43 `SystemTaskHandler` + `FireDispatcher` (scheduled tasks runtime)

The scheduled-tasks subsystem dispatches recurring or one-shot
tasks. `FireDispatcher` is the seam that fires a scheduled task
(typically into the REST surface); `SystemTaskHandler` is the
pluggable handler for AH-internal system tasks (e.g. audit-log
reaping).

**Traits.** `crates/ah-scheduled-tasks-runtime/src/fire_dispatcher.rs`:
`FireDispatcher`, `SystemTaskHandler`.

**`FireDispatcher` impls.**
`crates/ah-rest-server/src/scheduled_launch.rs::AdmittingFireDispatcher`
(production; every target in process: tasks through admission, the
delegated-agent inbound and task cancels through their route bodies);
`fire_dispatcher.rs::RestFireDispatcher` (HTTP, for a runner outside the
server); `stubs.rs::StubFireDispatcher` (stub).

**`SystemTaskHandler` impls.**
`crates/ah-rest-server/src/scheduled_task_system_handlers.rs::AuditLogReapHandler`
(production); plus the `StubSystemTaskHandler` test fixture
inline.

Supporting traits in the same crate:
`clock.rs::Clock` (test-controllable time source — single
production impl, classic DI seam).

## 4.44 `ProcessContainer` / `ContainedProcess` / `ProcessInspector` (per-OS process containment)

Cross-OS abstractions for putting an agent process into a
container (cgroups / job objects / sandboxes) and inspecting
contained processes from the supervisor.

**Traits.**
`crates/ah-proc-contain/src/traits.rs::{ProcessContainer,
ContainedProcess}`;
`crates/ah-proc-inspect/src/traits.rs::ProcessInspector`.

**`ProcessContainer` + `ContainedProcess` impls.**

- `crates/ah-proc-contain/src/linux/cgroup/container.rs::{CgroupContainer,
CgroupContainedProcess}` — Linux cgroup v2.
- `crates/ah-sandbox-windows/src/job_object.rs::JobObjectContainer` —
  Windows Job Object.

(The macOS path goes through §4.17 `SandboxProvider` rather than
a dedicated `ProcessContainer` because macOS uses sandbox
profiles, not a per-process container API.)

**`ProcessInspector` impls.**
`crates/ah-proc-inspect/src/linux/inspector.rs::LinuxProcessInspector`
(production); `crates/ah-proc-inspect/src/mock.rs::MockProcessInspector`
(tests).

These traits sit beneath §4.17 `SandboxProvider`: a sandbox
impl typically composes a per-OS `ProcessContainer` with the
sandbox policy.

## 4.45 `ExecutionBackend` (followerd execution backend)

How the `ah-followerd` daemon executes a queued follower job —
the seam that distinguishes a real local execution from a mock
in tests.

**Trait.** `crates/ah-followerd/src/execution.rs::ExecutionBackend`.

**Impls** (`crates/ah-followerd/src/execution.rs`):

- `LocalBackend` — production; spawns the work locally.
- `MockBackend` — test fixture.

Paired with §3.13 (follower agent nodes) and the SC15 fleet
follower work.

## 4.46 `FollowerProbe` (fleet leader → follower health probes)

How the SC15 leader-followers fleet orchestrator probes a
follower's health (mutagen sync, network, …).

**Trait.** `crates/ah-fleet-orchestrator/src/leader_followers.rs::FollowerProbe`.

**Impls** (same file):

- `MutagenFollowerProbe` — production; checks Mutagen sync
  daemon state.
- `MockFollowerProbe` — test fixture.

`HostCommandRunner` in the same module is the DI seam for the
shell-command path the probes use and is single-impl
(production only).

## 4.47 `RepositoryProvider` + `AgentCatalogProvider` (workspace data providers)

The pluggable data-source providers the CLI / TUI / GUI consume
for workspace metadata. Each one has a local-file impl and a
remote-REST impl, so the same view code drives a workstation
session or a remote-mode session.

**Traits.** `crates/ah-core/src/repository.rs::RepositoryProvider`;
`crates/ah-core/src/agent_catalog.rs::AgentCatalogProvider`.

**`RepositoryProvider` impls.**
`crates/ah-repo-providers/src/local.rs::LocalProvider` (local
filesystem walk; production); plus the remote-REST path via
`GenericRestTaskManager` (§4.8).

**`AgentCatalogProvider` impls** (`crates/ah-core/src/agent_catalog.rs`):
`LocalAgentCatalog` (local enumeration), `RemoteAgentCatalog`
(REST-backed).

Sibling enumeration traits in `crates/ah-core/src/` —
`repositories_enumerator.rs::RepositoriesEnumerator`,
`branches_enumerator.rs::BranchesEnumerator`,
`workspace_files_enumerator.rs::WorkspaceFilesEnumerator`,
`workspace_terms_enumerator.rs::WorkspaceTermsEnumerator`,
`agent_catalog.rs::AgentsEnumerator` — follow the same
local-vs-remote pairing pattern; impls live alongside §4.8
`TaskManager` and in the corresponding remote-REST clients.

## 4.48 `AutocompleteBackend` (TUI autocomplete plug-in)

How the TUI's task-entry / reply views populate autocomplete
suggestions (slash commands, files, branches, ...).

**Trait.** `crates/ah-tui/src/view_model/autocomplete/backend.rs::AutocompleteBackend`.

**Impls** (`crates/ah-tui/src/view_model/autocomplete/`):

- `local_backend.rs::LocalAutocompleteBackend` — local
  filesystem / catalog lookups.
- `remote_backend.rs::RemoteAutocompleteBackend` — REST-backed
  suggestions for remote-mode TUI sessions.

`AutocompleteManager` in `view_model/task_entry.rs` is the
consumer; its single production impl makes it a DI seam rather
than a runtime extension point.

## 4.49 Other notable traits

The grep over `^pub trait` in `crates/` (~210 hits) returns many
single-impl traits used as dependency-injection seams for testing
rather than as runtime extension points. The ones above are the
extensibility surface — i.e. places a downstream project could plug
in a new substrate / backend / agent. A few more deserve mention:

- `crates/agent-client-protocol/...` — the ACP wire format. The
  trait surface is owned upstream
  (<https://github.com/anthropics/agent-client-protocol>).
- `crates/ah-vm-recipe/src/...` — recipe schema and driver. The
  `StandardRecipeDriver` is currently the only impl; alternatives
  would arrive as new `VmOrchestrator` substrates (§4.1), not as
  parallel drivers (SC4 spec review, 2026-06-12).
- `crates/ah-semantic-index/src/lib.rs::SemanticIndex` +
  `embedding.rs::EmbeddingProvider` — semantic-index backend +
  embedding provider; today a single
  `SqliteSemanticIndex` / `FastEmbedProvider` pair, but trait-
  shaped so alternative embedding providers (cloud APIs, other
  local models) can plug in.
- `crates/ah-manager-agent/src/lib.rs::Tool` — the manager-agent
  Tool plug-in (consumed at runtime by the manager-agent's tool
  registry). Production impls in
  `crates/ah-scheduled-tasks-tools/src/manager_shim.rs`
  (`ScheduledTask*Tool`); the trait shape lets downstream
  consumers register additional tools.
- `crates/ah-cloud-bootstrap/src/lib.rs::Renderer` is the
  cloud-bootstrap payload renderer covered in §4.21; the
  individual `Renderer` impls under
  `crates/ah-cloud-bootstrap/src/adapters.rs` are enumerated
  there.

---

# Part 5 — Image build pipeline

The declarative replacement for the per-project hand-rolled shell
pipeline. SC4 (`ah vm` CLI tree + `ah-vm-recipe` crate) shipped the
core; SC11 added Docker dispatch; SC22 added the operator polish
(`promote`, `shell`, `import`, `gc` with `--older-than`); SC27 + SC28
landed the two-flavour split for Layer 2.

**Spec.** [`Project-VM-Recipes.md`](../specs/Project-VM-Recipes.md).

## 5.1 The layered model

| Layer | Built by                                             | Cached at                                                 | Owned by                     |
| ----- | ---------------------------------------------------- | --------------------------------------------------------- | ---------------------------- |
| 1     | OS vendor / cloud (out of AH scope)                  | Vendor                                                    | Vendor                       |
| 2     | `ah-vm-image-templates` flake + Packer + Dockerfile  | `${data_dir}/agent-harbor/layer2-cache/` + GHCR + AMI/etc | AH release pipeline          |
| 3     | `ah vm build --recipe <project>/.ah/vm-recipe.toml`  | `${data_dir}/agent-harbor/vm-recipe-cache/index.json`     | The project                  |
| 4     | `ah vm starting-point` (per-session materialization) | `${data_dir}/agent-harbor/starting-points/<digest>`       | Session-Starting-Points spec |

Layer 3 is the focus of SC4-SC11-SC22; the cache key composition is
the deterministic-rebuild contract per
[`Project-VM-Recipes.md` §_Cache key composition_](../specs/Project-VM-Recipes.md#cache-key-composition).
The key combines: base image content digest, recipe TOML hash, every
stage's input glob blob-sha256, every secret/host*file's
\_non-secret* metadata, and `ah --self-digest` (the SHA-256 of the
running `ah` binary itself, so a binary rebuild perturbs the key).

## 5.2 Two flavours per layer

VM bases (SC27): `ah-linux-nixos-base` (Family A, from this repo's
flake) and `ah-linux-ubuntu-base` (Family B, Dockerfile +
`install/install.sh --native`). Devcontainer bases (SC28):
`agent-harbor-nixos-devcontainer-base` and
`agent-harbor-ubuntu-devcontainer-base`. The pre-SC28 hybrid
(Ubuntu+Nix) was renamed to `agent-harbor-nix-on-ubuntu-base` and
ships for one deprecation release.

Recipes select the flavour with `[base].flavor = "nixos" | "ubuntu"`.
Layer-2.5 (`packaging/devcontainers/agents-base/`) carries three
flavour-specific variants (`Dockerfile.nixos`, `Dockerfile.ubuntu`,
`Dockerfile.legacy-hybrid`) dispatched by the recipe driver.

Build commands and the GHCR publish pipeline are documented in
[`Linux-Build-Host-Required-Work.md` §§3-5](../specs/Linux-Build-Host-Required-Work.md);
they require a Linux build host with substantial disk.

## 5.3 Recipe format + `ah vm build`

`crates/ah-vm-recipe/`:

- `src/schema.rs` — serde-derived TOML schema
  (`Recipe { recipe, base, stages, output, shutdown }`); `BaseKind`
  enum (`Vm` | `Devcontainer`); `Stage { run, user, only_if,
secrets, host_files, shares, ... }`.
- `src/expr.rs` — the `only_if` expression DSL
  (`platform == "linux"`, `arch == "aarch64"`, …).
- `src/cache.rs` — cache-key composition + the
  `${data_dir}/agent-harbor/vm-recipe-cache/index.json` lookup.
- `src/driver.rs` — the `StandardRecipeDriver` that orchestrates
  per-stage cache lookup → clone → boot → shares → stages → shutdown
  → finalize → tag. Dispatches by `BaseKind` to VM or Docker.
- `src/docker.rs` — the Docker dispatch path for
  `BaseKind::Devcontainer`.

`crates/ah-cli/src/vm/recipe.rs` — the CLI subcommand tree:
`ah vm build [--recipe …] [--from-stage <NAME>] [--keep-on-failure]`,
`ah vm rebuild`, `ah vm shell <image>`, `ah vm import <artifact>`,
`ah vm gc [--older-than <DURATION>]`, `ah vm promote <image> <tag>`,
`ah vm inspect <image>`, `ah vm push <image>`,
`ah vm starting-point` (per-session Layer 4 materialization), and
the top-level `ah --self-digest`.

## 5.4 Starting-point production

`ah vm starting-point` produces a Layer 4 artifact from a Layer 3
image — a session's workspace + branch state. The
session-starting-points contract lives in
[`Session-Starting-Points.md`](../specs/Session-Starting-Points.md);
the implementation entry point is `crates/ah-starting-point/` (the
`StartingPointProvider` trait + impls, §4.22).

---

# Part 6 — AHR recording — the recorder + uploader pipeline

The Agent Harbor Recording (AHR) format is a compressed binary log
of all events produced during a session. One AHR file per session;
the ground truth for replay and review.

**Spec.** [`AHR-Event-Fusion.md`](../specs/AHR-Event-Fusion.md)
(observer fusion model);
[`ah-agent-record.md`](../specs/ah-agent-record.md)
(`ah agent record` CLI).

**Key source files.**

- `crates/ah-recorder/` — the recorder engine (`PassthroughRecorder`,
  observer fusion buffer, AHR writer).
- `crates/ah-recorder/src/passthrough_recorder.rs` — the
  multi-observer PTY wrapper consumed by both the host's `ah agent
record` and the in-VM `InVmLocalServices::execute_agent`. In SC32
  the recorder is surfaced through `PtyRunningAgent`
  ([`RunningAgent.md`](../specs/RunningAgent.md)) so the same
  REST endpoints that drive ACP agents also drive PTY-recorded ones.
- `crates/ah-daemon/src/uploader.rs::AhrUploader` — the streaming
  uploader (§4.13).
- `crates/ah-rest-server/src/handlers/recording.rs` — host ingest;
  feeds the `RecordingAggregator` shared with local recordings.
- `crates/ah-rest-server/src/quic_recording_ingest.rs` — the QUIC
  push path the host uses to feed in-VM frames into the same
  aggregator.

## 6.1 Multi-observer fusion

Four independent observers produce records at different times for
the same agent action:

```
t0  LLM proxy        → tool_use parsed from API response
t1  agent executes the tool
t2  trace shim       → write() syscall intercepted
t3  trace shim       → file close detected → SNAPSHOT TRIGGER
t4  session watcher  → tool_result observed in JSONL
```

The four observers:

- **PTY recorder** — agent runs under a portable-pty PTY pair; every
  byte of terminal output is captured (`RecData` records).
- **MITM LLM proxy** — `crates/llm-api-proxy/`'s `TlsMitmProxy`
  intercepts the agent's HTTPS to OpenAI / Anthropic / Gemini and
  emits `LlmRequest` records with the full provider-superset
  `TokenUsage` payload. SC17 baked the dev CA into the base image
  (`/usr/local/share/ah-mitm/ca.{pem,fingerprint}` on Linux; System
  keychain on macOS) and wired the recorder env-var injection.
  Live MITM proxy startup is opt-in via `AH_IN_VM_MITM_ENABLE=1`
  while the SC22-D11 body stabilizes.
- **Command-trace shim** — `LD_PRELOAD` /
  `DYLD_INSERT_LIBRARIES` library at
  `/usr/local/lib/ah-trace-shim.{so,dylib}` (also SC17-baked)
  intercepts `execve` / `posix_spawn` / file writes at the syscall
  level. Emits `CommandExecuted` records and (the canonical signal)
  triggers AgentHarborFS snapshots when a file-write completes — the only
  moment where the on-disk state precisely matches what the agent
  thinks it just wrote.
- **Session-file watcher** — parses the agent's native JSONL
  (`~/.codex/sessions/...`, `~/.claude/...`) and emits
  `SessionFileEvent` records asynchronously.

`crates/ah-recorder` fuses these into a single AHR timeline so that
each snapshot is precisely correlated with the session event that
triggered it. The trace shim is the primary snapshot trigger because
it knows exactly when the filesystem mutation completes.

`LlmRequest` records carry the full provider-superset `TokenUsage`
payload (OpenAI / Anthropic / Gemini fields plus the raw provider
usage JSON for forward compatibility) so usage reporting can be
computed directly from AHR records without per-provider readers.

## 6.2 In-VM recording with upstream upload

When the recorder runs inside a VM/container (per §3.2.2), the AHR
file is written locally first
(`/var/lib/ah/recordings/<session_id>/events.ahr`) and then streamed
to the host via `AhrUploader::enqueue` → POST to
`/api/v1/sessions/{id}/recording/append`. The host's session store
ingests the frames into the same `RecordingAggregator` used for
local recordings; from the SSE / Task Details perspective the
session is indistinguishable from a local one.

Session-id linkage: the host mints the session id at
`vm-sessions/launch` time and passes it back to the in-VM service
inside the `ExecuteAgentRequest` envelope.

## 6.3 Snapshot triggering

The shim's `FileWritten` event is the canonical trigger for AgentHarborFS
snapshots. Snapshot creation is dispatched through the AgentHarborFS
daemon (§3.3) via the `SnapshotTrigger` trait (§4.16). End-to-end
shim-to-snapshot wiring shipped in SC31 — see the §9 status note in
the existing component-by-component layout below.

---

# Part 7 — Identity & Authentication

The host server is the trust root for everything that talks to it.
SC20 finalized the SC20 charter's "drop into an existing company
cluster" goal: identity sources, human-user authn, route authz, and
the audit trail are now all pluggable rather than SPIFFE-only.

**Spec.** [`Executor-Enrollment.md`](../specs/Executor-Enrollment.md)
§§3.3-3.7;
[`Credentials-Integration-Audit.md`](../specs/Credentials-Integration-Audit.md)
(what's wired vs stubbed today);
[`Credentials-Integration-Guide.md`](../specs/Credentials-Integration-Guide.md)
(operator setup walkthroughs).

## 7.1 `IdentityProvider` implementations

See §4.3.

## 7.2 OIDC JWT middleware for human users

`crates/ah-rest-server/src/auth.rs::AuthConfig` ships HS256 JWT
validation today with optional `iss` / `aud` claims and constant-time
API-key comparison. `Claims::roles` / `Claims::email` /
`Claims::sub` are parsed and surfaced for downstream handlers.
Tenant isolation (`crates/ah-rest-server/src/middleware/tenant.rs`)
is the only authz gate enforced today.

OIDC issuer-URL discovery, asymmetric JWKS, and a generic per-route
RBAC engine are tracked in
[`Credentials-Integration-Audit.md` §§2-3](../specs/Credentials-Integration-Audit.md#2-authn-surfaces);
they are the SC20 follow-up items.

## 7.3 RBAC

The chat-room domain has a working RBAC policy
(`crates/ah-rest-server/src/chat_rbac.rs`) used to govern which
operators can install bot integrations in which chat rooms; a
generic per-route RBAC engine for the wider REST surface is the
SC20 follow-up tracked in the audit doc. There is no `ah-rbac` crate
yet — `Claims::roles` flows through but no production handler reads
it for an authorization decision.

## 7.4 Audit log

SC20 wired `auth_success` / `auth_failure` events into the AHR sink
so authentication outcomes ride the same pipeline as session events.
The dedicated audit log file (separate from the AHR session log) is
a follow-up tracked alongside the RBAC engine.

## 7.5 Bootstrap-token flow for ephemeral cloud VMs

The §7.1 IdentityProvider model assumes a long-lived host that can
run `spire-agent`. Ephemeral cloud VMs spawned per session take a
different path defined by
[`Cloud-VM-Bootstrap-Wire.md`](../specs/Cloud-VM-Bootstrap-Wire.md)
(the BI1-BI5 + LR\* tracks):

1. Host server mints a short-lived (≤ 15 min, single-use) JWT scoped
   to a specific VM id, tenant, and project. Server renders the
   canonical `BootstrapPayload` (schema_version=1) carrying the
   token + server URL + server SPIFFE id + TLS pin + creator SSH
   pubkey + telemetry ids.
2. The cloud adapter (`crates/ah-cloud-vm/src/<provider>.rs`, see
   §4.1) renders that payload into the provider's first-boot carrier
   via the `Renderer` trait (§4.21) — AWS / GCP / Azure / Oracle /
   Hetzner / DO / OVH user-data field, OpenStack config-drive,
   KubeVirt cloud-init Secret, Nomad Template stanza, or the
   `AH_BOOTSTRAP_PAYLOAD_BASE64` env var for the SC10 devcontainer
   path.
3. At first boot the in-VM `ah server bootstrap-from-carrier`
   (oneshot `ah-bootstrap.service`) reads the carrier, scrubs it
   per [§6 IMDS-leak guards](../specs/Cloud-VM-Bootstrap-Wire.md#6-imds-leak-guards-in-image),
   seeds one row into
   `/var/lib/ah/enrollment-daemon/enrollments.toml`, and signals
   the long-lived `ah-enrollment-daemon.service` to redeem.
4. The enrollment-daemon POSTs the JWT to the server's
   `/api/v1/executors/enroll`; the server's `SvidIssuer` returns an
   X.509 SVID + trust bundle.
5. From here the daemon's QUIC connection to the server's fleet
   endpoint is the only credential surface; the JWT is discarded.

Cloud-native IID (Instance Identity Document) is preferred where
available — the in-VM agent fetches the cloud's signed identity
(AWS IMDSv2, GCP metadata, Azure managed identity) and posts it
instead of the JWT, removing the token from the trust path.
Implemented today: AWS / GCP / Azure verifiers (SC13). OCI / K8s
projected ServiceAccount / Nomad workload identity verifiers are
tracked as [`Accumulated-Followups.md` §4.1](../specs/Accumulated-Followups.md#41-iid_oci-k8s_projected_token-nomad_workload_identity-enrollment-handlers).

---

# Part 8 — Web UI / TUI / Electron GUI clients

(Process descriptions are in Part 3.7-3.10; this part covers the
non-process surfaces.)

## 8.1 TUI Dashboard

Terminal-based dashboard for launching and monitoring agent tasks,
integrated with terminal multiplexers (see §4.5). Provides a
task-centric interface with real-time activity streaming and
keyboard-driven navigation.

**Spec.** [`TUI-PRD.md`](../specs/TUI-PRD.md).

**Key source files.**

- `crates/ah-tui/` — main TUI implementation using Ratatui.
- `crates/ah-tui-multiplexer/` — multiplexer integration layer.
- `crates/ah-mux/` — backend implementations of `Multiplexer` (§4.5).
- `crates/ah-mux-core/` — the trait.

**Manual testing.**

- `just run-mock-tui-dashboard` — fully synthetic data via mock
  TaskManager.
- `just manual-test-tui [--repo NAME] [--fs TYPE]` — full TUI
  against an example repo in the test filesystem.
- `just manual-test-tui-remote [--mode {rest,mock,typescript-mock}]
[--scenario NAME] [--scenario-speed 0.5]` — remote-mode harness
  that boots a REST or mock server, seeds demo data, and attaches
  the dashboard via `ah tui --remote-server …`.

## 8.2 Agent Activity TUI (`ah tui acp-client`)

A structured activity view for ACP-compliant agents: tool use, file
edits, command execution, agent thoughts. Operates in production
mode (spawns a real ACP agent and renders activity) and in two
testing modes (scenario playback and full-stack via `just
manual-test-agent-start`).

**Spec.** [`ACP.md`](../specs/ACP.md).

**Key source files.**

- `crates/ah-tui/src/acp_client.rs` — ACP client TUI.
- `crates/ah-tui/src/bin/mock_agent_session.rs` — mock agent session
  viewer.
- `crates/ah-agents/src/acp_session.rs` — ACP session management.
- `crates/ah-agents/src/tui_session.rs` — TUI session configuration.

Execution modes:

1. **Production** — launched automatically by `ah agent start
--agent acp` (via ACP executor). Spawns the actual ACP agent
   binary.
2. **Scenario playback** (`just run-mock-agent-session`) — loads
   scenario YAML files defining ACP event sequences; useful for UI
   development and visual regression.
3. **Full stack** (`just manual-test-agent-start`) — full integration
   chain (`ah agent start` → `ah tui acp-client` → real/mock agent).

Command tracing integration (M4): when `--task-manager-socket` is
provided, the command-tracing shim can be injected to give
fine-grained process visibility via
`LD_PRELOAD`/`DYLD_INSERT_LIBRARIES`. See
[`M4-Command-Tracing-Integration-Design.md`](M4-Command-Tracing-Integration-Design.md).

## 8.3 WebUI

Browser-based interface for task creation, monitoring, and
management. SolidJS-based; real-time activity streaming via SSE;
IDE integration launchers (VS Code, Cursor, Windsurf).

**Spec.** [`WebUI-PRD.md`](../specs/WebUI-PRD.md).

**Key source files.**

- `webui/` — the SolidJS application.
- `crates/ah-rest-client/` — typed API client used by Electron and
  internal Rust callers; the WebUI uses the same OpenAPI but
  generates its own TypeScript client.

**Communication.** All operations go through the unified server's
REST API + SSE / WebSocket subscriptions. Post-SC2 the WebUI no
longer talks to a separate `ah webui` daemon — `ah webui` is now a
thin discovery+attach helper that ensures the unified server is
running and prints its REST URL.

## 8.4 Electron GUI

Process layout in Part 3.9.

**Spec.** [`Agent-Harbor-GUI.md`](../specs/Agent-Harbor-GUI.md).

**Key source files.**

- `electron-app/` — the Electron application with Node.js build
  system.
- `electron-app/src/main/index.ts` — main process (window management,
  IPC).
- `electron-app/src/main/browser-automation/` — browser automation
  adapters.
- `apps/macos/AgentHarbor/` — macOS-specific SwiftUI host app + the
  FSKit extension bundle (§2.4).

**PID-file coordination.** Electron locates the running server via
the SC2 `server.pid` file (with `daemon.pid` symlink as the back-
compat shim). The PID file carries the REST port; Electron does NOT
hardcode 3001.

**Bundled CLI.** In production, the `ah` binary is at
`Contents/Resources/cli/ah-<arch>` and the Electron app shells out
to it for everything (the SC2 unified server is just `ah server
start` with the right flags).

---

# Part 9 — Commercial platform layer (the `platform/` submodule)

The `platform/` directory is a private git submodule shipping the
commercial platform layer that talks to the open-source `ah` CLI via
the same REST API the WebUI / TUI / Electron consume. The two halves
are deployed together (`ah server start` hosts both the open-source
REST surface and the platform-bot surfaces) but architecturally
separate.

**Spec.** [`Platform-Commercial.md`](../specs/Platform-Commercial.md);
[`Platform-Login-and-Credential-Sync.md`](../specs/Platform-Login-and-Credential-Sync.md).

**Crates** (under `platform/crates/`):

- `ah-auth` — authentication primitives: JWT, OAuth, password
  hashing, rate limiting, token management.
- `ah-billing` — Stripe integration: checkout, webhooks, usage
  metering, dunning.
- `ah-platform-api` — HTTP API: auth, executor, team, org, and
  invitation handlers with middleware.

**TypeScript surface** (under `platform/src/`):

- `viewmodel/` — view-models for admin, auth, billing, onboarding,
  security, teams.
- `stories/` — Storybook stories for admin, auth, onboarding, portal.
- `nav/` — platform navigation items.

## 9.1 Credentials management + sync

Per [`Credentials-Management.md`](../specs/Credentials-Management.md)
the open-source `ah credentials` command manages third-party agent
tokens (Codex / Claude / Cursor / Gemini). The platform layer adds
multi-tenant sync — a developer logs into the platform once and
their local `ah credentials store` is synced to other workstations
through the commercial cloud.

The integration audit + guide
([`Credentials-Integration-Audit.md`](../specs/Credentials-Integration-Audit.md),
[`Credentials-Integration-Guide.md`](../specs/Credentials-Integration-Guide.md))
are the SC20 deliverables that document what's wired today and how
an operator drops AH into an existing IdP/PKI/RBAC stack.

## 9.2 Multi-tenant access point

The same `ah server start` process, with platform credentials
configured, exposes the multi-tenant platform API. Tenant isolation
is enforced by `crates/ah-rest-server/src/middleware/tenant.rs` and
the per-handler tenant scope checks.

## 9.3 Telemetry + observability

Bot tokens are encrypted at rest (`AH_TOKEN_ENCRYPTION_KEY_PATH` →
`crates/ah-bot-manager/src/...::TenantDataKeyManager`). The
tray-metrics SSE feed
(`crates/ah-rest-server/src/tray_metrics.rs`) carries aggregate
active-agent and token-rate data for the GUI tray icon.

---

# Part 10 — AgentHarborFS Daemon and modes

Core filesystem service that provides cross-platform filesystem
snapshots, per-process mounting, and overlay filesystem
capabilities. Implements copy-on-write snapshots, writable branches
from snapshots, and process-scoped filesystem views. On macOS,
integrates with the AgentHarborFS interpose shim for zero-overhead data
I/O while maintaining overlay semantics through API interposition.

**Spec.** [`AgentHarborFS/AgentHarborFS.md`](../specs/AgentHarborFS/AgentHarborFS.md);
[`AgentHarborFS/macOS-FS-Hooks.md`](../specs/AgentHarborFS/macOS-FS-Hooks.md).

**Key source files.**

- `crates/agentharborfs-core/` — core Rust library implementing filesystem
  logic, snapshots, and branch management. Plus the `Backstore` /
  `StorageBackend` / `LowerFs` traits (§4.25-4.26).
- `crates/agentharborfs-daemon/` — daemon service that manages filesystem
  state and provides control-plane APIs (Part 3.3).
- `crates/agentharborfs-cas/` — content-addressed blob store (§4.27).
- `crates/agentharborfs-interpose-shim/` — macOS interposition library
  that hooks filesystem APIs for zero-overhead I/O (§2.2).
- `crates/agentharborfs-fuse-host/` — Linux + macOS FUSE host (§2.6).
- `crates/agentharborfs-winfsp-host/` — Windows WinFsp host (§2.5).
- `crates/agentharborfs-fskit-host/` — macOS FSKit host (§2.4).
- `crates/agentharborfs-fskit-bridge/`, `crates/agentharborfs-fskit-sys/`,
  `crates/agentharborfs-fskit-unified/`, `crates/agentharborfs-ffi/` — FFI
  surfaces consumed by the FSKit extension bundle.
- `crates/agentharborfs-e2e-tests/`, `crates/agentharborfs-concurrency-stress-tests/`,
  `crates/agentharborfs-fuse-stress/`, `crates/agentharborfs-microbench/` —
  test + benchmark crates.
- `crates/agentharborfs/` — the user-facing facade (`AgentHarborFsMode` and
  friends; §4.4.1).
- `crates/agentharborfs-control-cli/` — `agentharborfs-control-cli` operator CLI
  (§1.2.1).

**Testing.**

- `just test-daemon-integration` — daemon integration tests.
- `just test-fuse-basic <mountpoint>` — manual FUSE mounting.

**Communication.**

- **Agent starter / in-VM services:** request filesystem snapshots
  and branch creation for workspace isolation.
- **Interpose shim (macOS):** CFMessagePort for control-plane;
  SCM_RIGHTS file-descriptor passing for data-plane bypass.
- **Platform glue:** Linux uses FUSE; Windows uses WinFsp; macOS
  uses FSKit + optional interposition.
- **Backstore management:** provisions RAM disks or host filesystem
  directories for upper-layer storage.
- **Snapshot export:** native ZFS/BtrFS/ReFS where available; falls
  back to selective file copying.

**Status note.** SC31 closes the in-VM AgentHarborFS gap. The SC27 Family
A (NixOS) + Family B (Ubuntu) Layer-2 base images, the three SC28
devcontainer base flavours, and the Tart macOS image all bake
`agentharborfs-daemon` and start it at boot on
`/var/lib/agentharborfs-daemon/agentharborfs.sock` (NixOS module
`nix/nixos-modules/agentharborfs-daemon.nix`; Ubuntu systemd unit
`packaging/sc27-base-images/ubuntu/agentharborfs-daemon.service`;
devcontainer entrypoint shim forks the daemon when the binary is
present). `InVmLocalServices::execute_agent` instantiates an
`AgentHarborFsProvider` per session (kind chosen from
`ExecuteAgentRequest.fs_snapshots`), pivots the agent's cwd to the
branch's `/branches/<id>/...` exec path, and threads an
`AgentHarborFsSnapshotTrigger` into the SC17 command-trace shim handler so
each `FileWrite` event captures a CoW snapshot — completing the
`AHR-Event-Fusion.md` §Design primary trigger contract and closing
[`Accumulated-Followups.md` §1.2](../specs/Accumulated-Followups.md#12-snapshot-trigger-filewritten--agentharborfs-snapshot--shipped-sc31).
The dispatcher's `LocalServices` methods (`read_branch_file`,
`branch_diff`, `branch_status`, …) now consult `agentharborfs_sessions`
first so they operate on the live CoW overlay; sessions without an
AgentHarborFS branch retain the SC21-D3 git-backed fallback.

---

# Part 11 — Developer dogfood — `.ah/vm-recipe.toml`

agent-harbor is the first consumer of the SC4 recipe framework: this
repo's own `.ah/vm-recipe.toml` (plus `.ah/devcontainer-recipe.toml`
and `.ah/devcontainer-recipe-ubuntu.toml`) produces the dogfood
Layer-3 image `ah-macos-tahoe-agent-harbor` via `ah vm build`.

The single bootstrap stage
(`scripts/dev-vm/stages/agent-harbor-bootstrap.sh`) clones the repo
from a host share, initializes the `platform` submodule via
`file://`, sanity-checks `ah --version`, and probes for
codex/claude/cursor-cli. The previously hand-rolled
`scripts/dev-vm/m7-dogfood.sh` will be retired once the deferred
stages (nix-develop warmup, FSKit extension setup, cargo build
--tests) are reintroduced as separate `[[stage]]` blocks against an
LR3 base image carrying the agentic-toolchain closure.

The SC6 demo
(`ah codex --sandbox vm --project-image ah-macos-tahoe-agent-harbor`)
is the public proof of the end-to-end loop.

**What the TUI sees.** Once SC32 lands fully, the TUI's session view
holds a `RemoteRunningAgent`
([`RunningAgent.md`](../specs/RunningAgent.md)) against the
local daemon's REST API. Whether the agent is running in-process,
in a devcontainer, or in an LR3 VM is invisible to the TUI: the same
`send_input` / `subscribe_events` / `stop` calls work end-to-end.

---

# Part 12 — Inter-component communication

The wire surfaces between AH processes. Each section names the
transport, the endpoint convention, and where to find the
schema/contract.

## 12.1 REST APIs (Axum, JSON over HTTP/1.1+2)

The single REST surface is hosted by `ah server start`. 63 handler
modules under `crates/ah-rest-server/src/handlers/`. Contract:
[`REST-Service/API.md`](../specs/REST-Service/API.md). OpenAPI
assembly at `crates/ah-rest-server/src/handlers/openapi.rs`. Typed
clients: `crates/ah-rest-client/`, `crates/ah-rest-client-mock/`,
`crates/ah-rest-mock-client/`.

## 12.2 Fleet QUIC channel (executor ↔ server)

Bidirectional control channel. Hello/HelloAck handshake on a bidi
stream, then `ControlMessage` frames + `PullRpcRequest` streams.
Schema: `crates/ah-executor-control-proto/`. Wire path:
`crates/ah-cli/src/agent/access_point.rs::handle_executor_connection`
(server side); `crates/ah-cli/src/server/enrollment_pool.rs` +
`pull_rpc_dispatcher.rs` (executor side).

## 12.3 UDS / control sockets

- Server control socket:
  `$XDG_RUNTIME_DIR/agent-harbor/control.sock` (Linux),
  `$TMPDIR/agent-harbor/control.sock` (macOS),
  named pipe `\\.\pipe\agent-harbor-control` (Windows). Protocol
  in `crates/ah-daemon/src/rpc/`.
- ACP gateway: `ah_acp_bridge::default_uds_path()`. JSON-RPC.
  Schema: `crates/ah-acp-bridge/`, `crates/ah-rest-server/src/acp_bridge.rs`.
- TaskManager socket (per-host): `task_manager.sock`. Schema:
  `crates/ah-core/src/task_manager_wire.rs`.
- Notification socket (per-host): `notification.sock`. Schema:
  `crates/ah-cli/src/server/enrollment_ipc.rs`.
- AgentHarborFS daemon socket:
  `/var/lib/agentharborfs-daemon/agentharborfs.sock` (Linux),
  CFMessagePort (macOS), WinFSP named pipes (Windows). Schema:
  `crates/agentharborfs-proto/`.
- Per-session sockets (recorder ↔ shim, recorder ↔ proxy): paths
  under `$XDG_RUNTIME_DIR/agent-harbor/sessions/<id>/`.

## 12.4 Pull-RPC (SC7)

`PullRpcRequest` frames travel over the fleet QUIC bidi stream from
server → executor; responses travel back over the same stream.
Methods listed in §3.2.3. Schema:
`crates/ah-executor-control-proto/`.

## 12.5 Broadcast channels for SessionEvents

Tokio `broadcast::Sender<SessionEvent>` instances feed:

- SSE clients via the REST server's `/sessions/{id}/events` endpoint.
- Local in-process clients (TUI, ACP gateway).
- The platform-bot supervisors (the `bot_supervisor.rs` factory).

## 12.6 Cross-process IPC patterns

- **SCM_RIGHTS fd passing** — AgentHarborFS interpose mode (data plane).
- **CFMessagePort** — AgentHarborFS interpose mode (control plane on macOS).
- **`DYLD_INSERT_LIBRARIES` / `LD_PRELOAD` env handoff** — shim
  injection into agent processes.
- **`AH_BOOTSTRAP_PAYLOAD_BASE64` env handoff** — devcontainer
  bootstrap.
- **Virtio-fs / 9P shares** — VM bootstrap and host-share recipes.
- **fw_cfg** — QEMU bootstrap.
- **cloud-init / NoCloud ISO / config-drive** — cloud-VM bootstrap.

---

# Part 13 — Storage + on-disk artifacts

## 13.1 SQLite databases

- Daemon state: `state.db` (path in §"`ah` CLI database / state" below).
- Enrollment registry: `enrollments.toml` (per-host;
  `$XDG_STATE_HOME/agent-harbor/enrollment-daemon/enrollments.toml`
  on Linux).
- Channels DB: under `crates/ah-bot-manager/`.

## 13.2 PID files

- Server: `server.pid` (paths in §"`ah` server PID file").
- Backward-compat `daemon.pid` symlink during SC2 → SC7 deprecation.
- Per-session recorder PID file: under the session's recordings dir.

## 13.3 AHR files

- Per-session: `/var/lib/ah/recordings/<session_id>/events.ahr`
  (in-VM); `~/Library/Application Support/agent-harbor/recordings/...`
  (host macOS); equivalent under XDG on Linux.
- Sidecar `.uploaded` markers track the last acknowledged sequence
  for resumable upload.

## 13.4 Bootstrap payload artifacts

- Cloud-VM `cloud-init.user-data` or NoCloud ISO.
- KubeVirt `Secret` resource carrying the cloud-init blob.
- Devcontainer `AH_BOOTSTRAP_PAYLOAD_BASE64` env var.

## 13.5 Per-cloud credential files

- `~/.aws/credentials`.
- `~/.config/gcloud/application_default_credentials.json`.
- `~/.azure/credentials`.
- `~/.oci/config`.
- `~/.config/openstack/clouds.yaml`.
- Plus `HCLOUD_TOKEN`, `DIGITALOCEAN_TOKEN`, OVH-specific files.

## 13.6 Image cache directories

- Layer 2: `${data_dir}/agent-harbor/layer2-cache/`.
- Layer 3: `${data_dir}/agent-harbor/vm-recipe-cache/index.json`.
- Layer 4: `${data_dir}/agent-harbor/starting-points/<digest>`.

## 13.7 Server identity material

- `$XDG_CONFIG_HOME/agent-harbor/server-identity.{crt,key}` —
  workstation-mode self-signed CA.

---

# Part 14 — Build + packaging artifacts

## 14.1 Linux native packages

`packaging/nfpm/` produces `.deb`, `.rpm`, `.apk`. The Linux AppImage
is the Electron app's. `packaging/portable/` produces a
no-install tarball. `packaging/systemd/` ships the systemd units
described in Part 1.4.2.

## 14.2 Container images (GHCR)

`packaging/devcontainers/` and `packaging/sc27-base-images/`
produce:

- `ghcr.io/agent-harbor/cloud-vm-base-<arch>` — Family A and Family
  B Layer-2 VM bases (also serves as KubeVirt containerDisk source).
- `ghcr.io/agent-harbor/agent-harbor-nixos-devcontainer-base`.
- `ghcr.io/agent-harbor/agent-harbor-ubuntu-devcontainer-base`.
- `ghcr.io/agent-harbor/agent-harbor-nix-on-ubuntu-base` (legacy
  hybrid, one-release deprecation).

## 14.3 Tart VM images (macOS)

`scripts/dev-vm/build-tart-image.sh` + `scripts/dev-vm/stages/`
produce the dogfood `ah-macos-tahoe-agent-harbor` Layer-3 image
(see Part 11).

## 14.4 macOS `.app` bundle

`apps/macos/AgentHarbor/` + `build-universal.sh` + `build-rust-libs.sh`.
Inventory in §1.4.1.

## 14.5 Windows MSI

`packaging/windows/` (in progress) — see §1.4.4.

## 14.6 Homebrew + Melpa + MELPA recipe

`packaging/homebrew/`, `packaging/melpa/` — distribution recipes for
the editor-integration packages.

---

# Part 15 — Log Files and Debugging

## 15.1 Manual testing scripts

- **Script logs:** `working-directory/user-home/script.log` where
  `working-directory` is auto-generated based on test parameters
  (`--fs` and `--repo`).
- **Request/response logs:** `working-directory/user-home/session.log`
  (when logging is enabled).
- **Remote harness logs:** the remote orchestration script stores
  structured artifacts under `manual-tests/runs/<run-id>/` and
  `manual-tests/logs/<run-id>/`. Server stdout/stderr is captured in
  `manual-tests/logs/<run-id>/rest-server.log` for both REST and mock
  modes.

## 15.2 Remote manual-mode troubleshooting

- **Ports already in use:** Both the REST and mock servers default to
  `127.0.0.1:38080`/`38180`. Use `just manual-test-tui-remote --port
39080` when another process occupies the default sockets.
- **Missing dependencies:** the harness delegates to `cargo run -p
ah-rest-server` (or the prebuilt binary when `--no-build` is set).
  Run `nix develop` before invoking the script so the Rust toolchain
  and target binaries are available.
- **Multiplexer focus issues:** when launching inside an existing
  tmux/zellij session, the dashboard may detect and reuse the parent
  multiplexer. Pass extra arguments after `--`, e.g. `just
manual-test-tui-remote -- --multiplexer tmux`, to force a fresh
  window.

## 15.3 Mock TUI Dashboard

- **Trace logs:** `tests/tools/mock-tui-dashboard/tui-mvvm-trace.log`
  (when `RUST_LOG` is set).

## 15.4 WebUI automated tests

- **Test logs:** `webui/e2e-tests/test-results/logs/test-run-*/`
  directories.
- **Analysis command:** `just webui-test-failed`.

## 15.5 `ah` CLI command logs

- **Linux:** `~/.local/share/agent-harbor/agent-harbor.log`
- **macOS:** `~/Library/Logs/agent-harbor.log`
- **Windows:** `%APPDATA%\agent-harbor\agent-harbor.log`

## 15.6 `ah` server PID file (SC2)

- **Linux:** `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/server.pid`
- **macOS:** `~/Library/Application Support/agent-harbor/server.pid`
- **Windows:** `%LOCALAPPDATA%\agent-harbor\server.pid`

A `daemon.pid` symlink at the legacy path is also written during the
deprecation window (removal tracked as SC7).

## 15.7 `ah` CLI database / state

- **Linux:** `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/state.db`
  (or `$AH_HOME/state.db` if `AH_HOME` is set).
- **macOS:** `~/Library/Application Support/agent-harbor/state.db`
  (or `$AH_HOME/state.db`).
- **Windows:** `%LOCALAPPDATA%\agent-harbor\state.db` (or
  `$AH_HOME/state.db`).

## 15.8 Live log monitoring

- `ah session logs -f` — follow live session logs in real time.

## 15.9 AHR inspection

- `inspect_ahr <path>` — dump an AHR file's frame stream as JSON;
  built from `crates/ah-recorder/tests/tools/inspect_ahr.rs`.

---

# Appendix A — Retired components

Components that existed in earlier drafts and were retired during
the SC1-SC32 work. Listed here so existing references resolve to a
canonical replacement.

| Retired                                                              | Replaced by                                                                                                      | When                                             |
| -------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- | ------------------------------------------------ |
| `ah daemon serve` (separate REST process)                            | `ah server start` (unified)                                                                                      | SC2 (alias for 1 release; SC7 removes the alias) |
| `daemon.pid` PID file path                                           | `server.pid` (symlink-back-compat during deprecation)                                                            | SC2 / SC7                                        |
| Devcontainer dual-REST hop (`run_in_devcontainer`)                   | Unified pull-RPC topology via `devcontainer_session_launcher`                                                    | SC10 (commit `ae7bba240`)                        |
| Cross-compile lane `scripts/cross-compile/aarch64-linux.sh` for SC15 | SC27 Family A NixOS base image (built from this repo's flake)                                                    | SC27 (script kept for ad-hoc use)                |
| Parallel `RecipeBackend` trait (proposed pre-SC4)                    | Default methods on `VmOrchestrator` (`finalize_as_image`, `image_digest`, `suspend_to_image`)                    | SC4 spec review 2026-06-12                       |
| SC11 single Layer-2 devcontainer (Ubuntu+Nix hybrid)                 | SC28 two-flavour split (`nixos`, `ubuntu`); hybrid kept as `agent-harbor-nix-on-ubuntu-base` deprecation alias   | SC28                                             |
| LR4 `ah server start` access-point + `ah daemon` separate REST       | SC2 single `ah server start` hosting REST + fleet QUIC + ACP + recording + tray                                  | SC2 / SC22                                       |
| Pre-SC32 separate REST endpoints for ACP / PTY / Remote agents       | Unified `RunningAgent` trait surface                                                                             | SC32                                             |
| Pre-SC17 host-only command-trace shim                                | SC17 in-VM-baked shim with `FileWritten` snapshot trigger                                                        | SC17 / SC31                                      |
| Pre-SC31 in-VM session writing directly to git                       | SC31 `AgentHarborFsProvider` + per-session CoW overlay; git fallback retained for sessions without AgentHarborFS | SC31                                             |

---

# Appendix B — See also

## B.1 SC plan + status indices

- [`AH-Server-Consolidation.plan.org`](../milestones/AH-Server-Consolidation.plan.org) —
  the master SC1-SC32 tracking plan and per-milestone test matrix.
- [`Linux-Build-Host-Required-Work.md`](../specs/Linux-Build-Host-Required-Work.md) —
  SC29 consolidated index of deferrals that need a Linux build host.
- [`Accumulated-Followups.md`](../specs/Accumulated-Followups.md) —
  SC29 catalogue of host-portable follow-ups.
- [`SC16-Stabilization-Report.md`](../specs/SC16-Stabilization-Report.md) —
  SC17-SC26 reconciliation closeout.

## B.2 Architectural specs

- [`REST-Service/API.md`](../specs/REST-Service/API.md) —
  REST + single-topology contract.
- [`Auto-Daemonization.md`](../specs/Auto-Daemonization.md) —
  on-demand spawn + idle shutdown + PID-file schema.
- [`Executor-Enrollment.md`](../specs/Executor-Enrollment.md) —
  multi-server enrollment + IdentityProvider model.
- [`RunningAgent.md`](../specs/RunningAgent.md) —
  SC32 unified agent surface.
- [`Cloud-VM-Bootstrap-Wire.md`](../specs/Cloud-VM-Bootstrap-Wire.md) —
  BootstrapPayload + per-cloud carrier mapping.
- [`Cloud-VM-Adapters.md`](../specs/Cloud-VM-Adapters.md) +
  [`Cloud-VM-Adapters.status.md`](archive/milestone-status/Cloud-VM-Adapters.md) —
  the 11 cloud adapters + Kubernetes / KubeVirt / Nomad.
- [`Cloud-VM-Base-Images.md`](../specs/Cloud-VM-Base-Images.md) —
  Layer-2 image lifecycle + two-flavour split.
- [`Project-VM-Recipes.md`](../specs/Project-VM-Recipes.md) —
  recipe TOML + `ah vm build` driver.
- [`Nix-Devcontainer/Devcontainer-Design.md`](../specs/Nix-Devcontainer/Devcontainer-Design.md) —
  devcontainer layered model.
- [`Session-Starting-Points.md`](../specs/Session-Starting-Points.md) —
  Layer-4 starting-point contract.
- [`SC8-In-VM-Recording.md`](../specs/SC8-In-VM-Recording.md) —
  in-VM recording stack.
- [`AHR-Event-Fusion.md`](../specs/AHR-Event-Fusion.md) —
  multi-observer fusion model.
- [`AgentHarborFS/AgentHarborFS.md`](../specs/AgentHarborFS/AgentHarborFS.md),
  [`AgentHarborFS/macOS-FS-Hooks.md`](../specs/AgentHarborFS/macOS-FS-Hooks.md) —
  AgentHarborFS architecture.
- [`Credentials-Management.md`](../specs/Credentials-Management.md) +
  [`Credentials-Integration-Audit.md`](../specs/Credentials-Integration-Audit.md) +
  [`Credentials-Integration-Guide.md`](../specs/Credentials-Integration-Guide.md) —
  the SC20 credentials surface.
- [`TUI-PRD.md`](../specs/TUI-PRD.md),
  [`WebUI-PRD.md`](../specs/WebUI-PRD.md),
  [`Agent-Harbor-GUI.md`](../specs/Agent-Harbor-GUI.md) —
  client surfaces.
- [`Terminal-Multiplexers/TUI-Multiplexers-Overview.md`](../specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md) —
  multiplexer plug-in point.
- [`ACP.md`](../specs/ACP.md) — Agent Client Protocol.
- [`Platform-Commercial.md`](../specs/Platform-Commercial.md),
  [`Platform-Login-and-Credential-Sync.md`](../specs/Platform-Login-and-Credential-Sync.md) —
  commercial platform layer.
- [`3rd-Party-Agents/`](../specs/3rd-Party-Agents/) —
  per-agent integration docs.
- [`Agent-Messaging-and-Presence-Adapters.md`](../specs/Agent-Messaging-and-Presence-Adapters.md) —
  chat adapter family.
