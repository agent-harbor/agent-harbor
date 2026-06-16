<!-- cspell:ignore bidi -->

# Agent Harbor Component Architecture

This document describes how Agent Harbor's processes, daemons, and library
crates are wired together as of the SC1-SC29 consolidation work (the
"Server Consolidation" track, completed mid-2026). It is intended to be
read by two audiences:

- **Operators** deploying AH — workstation, shared bastion, cluster — who
  need to know which processes run where and how they talk to each other.
- **Contributors** changing the code, who need to know which crate to
  open for a given responsibility and which spec doc governs it.

The system is shaped around one architectural rule:

> **One topology, always.** A workstation is the degenerate case of the
> distributed deployment, not a separate code path. There is always a
> server and an executor; on a workstation they happen to be co-resident
> and auto-spawn on first CLI use.

The cross-cutting spec for this rule is
[`REST-Service/API.md` §"Single-topology architecture: persistent
executor + server"](../specs/Public/REST-Service/API.md#single-topology-architecture-persistent-executor--server).
The SC tracking plan is
[`AH-Server-Consolidation.plan.org`](../specs/Public/AH-Server-Consolidation.plan.org).
Two consolidated indices catalogue the deferred work:
[`Linux-Build-Host-Required-Work.md`](../specs/Public/Linux-Build-Host-Required-Work.md)
(needs a Linux build host) and
[`Accumulated-Followups.md`](../specs/Public/Accumulated-Followups.md)
(host-portable follow-ups).

## Overview

### The two long-lived processes per host

Every AH host — workstation, CI worker, cloud VM, container, Kubernetes
pod — runs **at most two** long-lived AH processes:

| Process                      | Role     | Binary subcommand            | Spec                                                                                       |
| ---------------------------- | -------- | ---------------------------- | ------------------------------------------------------------------------------------------ |
| `ah server start`            | server   | `ah server start`            | [`AH-Server-Consolidation.plan.org`](../specs/Public/AH-Server-Consolidation.plan.org) SC2 |
| `ah server enrollment-agent` | executor | `ah server enrollment-agent` | [`Executor-Enrollment.md`](../specs/Public/Executor-Enrollment.md) §2                      |

Both are the same `ah` binary launched with different subcommands. On a
workstation they are both auto-spawned on demand the first time any
`ah <anything>` invocation needs them (see
[`Auto-Daemonization.md`](../specs/Public/Auto-Daemonization.md)). On a
shared host an operator installs supervised units (systemd / launchd /
Windows SCM) that own the lifecycle.

The pre-SC2 split — a separate `ah daemon serve` for REST + a separate
`ah server start` for fleet QUIC — has been retired. `ah daemon serve`
survives for one release cycle as an alias that redispatches into
`ah server start` (so a predecessor's hot-upgrade dance can spawn a
successor across the rename). The retired surface is summarized in the
"Retired components" appendix at the end of this document.

### Auto-daemonization

Any `ah` invocation that needs the server (the CLI's `DaemonDiscovery`
helper, `ah webui`, the ACP client, agent launchers) lazily spawns
`ah server start --no-access-point-loop` if the PID file is missing or
stale. The spawned process detaches via `setsid()`, writes its
loopback REST port + control-socket path into the PID file, and idles
out after a configurable inactivity window (default 24 h).

PID-file paths (the file format is the JSON schema in
[`Auto-Daemonization.md` §_PID file schema_](../specs/Public/Auto-Daemonization.md#pid-file-schema)):

- Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/server.pid`
- macOS: `~/Library/Application Support/agent-harbor/server.pid`
- Windows: `%LOCALAPPDATA%\agent-harbor\server.pid`

During the deprecation window a backward-compatible symlink at the old
`daemon.pid` path is also written, so an Electron build looking for the
old name still finds the new process. The symlink removal is tracked
as SC7.

The executor (`ah server enrollment-agent`) has the same on-demand
shape: socket activation (or a server-side `systemctl start` /
`launchctl kickstart`) brings it up when work appears, an idle window
shuts it down when there's nothing to do.

### The four-layer image model + two flavours

Every VM and devcontainer artifact AH ships fits in a four-layer stack:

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
  `pkgs.ah` resolves against the image's own Nix store, eliminating the
  cross-store interpreter mismatch SC26 documented.
- **Family B (Ubuntu-based)** — built from a Dockerfile that runs
  `install/install.sh --native` and pulls a static-musl `ah` from
  `apt.agent-harbor.com`.

Recipes pick a flavour with `[base].flavor = "nixos" | "ubuntu"`. The
governing specs are
[`Cloud-VM-Base-Images.md` §3.1](../specs/Public/Cloud-VM-Base-Images.md#31-linux-image-flavors-sc27)
(VMs) and
[`Nix-Devcontainer/Devcontainer-Design.md` §"Layered Images"](../specs/Public/Nix-Devcontainer/Devcontainer-Design.md)
(devcontainers).

---

## 1. `ah server start` — the unified server process

**Description.** The single long-lived per-host server. Hosts the
REST/SSE/WebSocket API, the fleet QUIC endpoint executors connect back
to, the ACP gateway, the control socket, the `TaskManager` socket, the
AHR recording aggregator, and the tray-metrics SSE feed. One process per
OS user; auto-spawned on demand; supervised by launchd/systemd on hosts
that want it.

This is the consolidation of what used to be two processes
(`ah daemon serve` + `ah server start` access-point), per SC2.

**Spec.**
[`AH-Server-Consolidation.plan.org`](../specs/Public/AH-Server-Consolidation.plan.org)
SC2 (consolidation contract);
[`Auto-Daemonization.md`](../specs/Public/Auto-Daemonization.md)
(lifecycle); [`REST-Service/API.md`](../specs/Public/REST-Service/API.md)
(REST contract).

**Key source files.**

- `crates/ah-cli/src/agent/access_point.rs` — the consolidated
  entrypoint (`AccessPointArgs::run`); hosts the fleet QUIC acceptor
  and constructs the `UnifiedServerConfig` consumed by both halves.
- `crates/ah-cli/src/daemon/{mod,runtime,serve,activate,upgrade,status,footprint}.rs`
  — SC2 split of the old monolithic `daemon.rs`; `serve.rs` is the
  thin deprecation alias that redispatches to `ah server start`.
- `crates/ah-rest-server/` — REST API implementation (handlers,
  middleware, `AppState`, executor presence registry, SVID issuer).
- `crates/ah-daemon/` — shared lifecycle helpers (PID file, client
  discovery, recorder, uploader); to be renamed to `ah-server-host`
  in a follow-up.
- `crates/ah-cli/src/webui.rs`, `tui.rs`, `acp.rs` — discover-or-spawn
  callers that auto-daemonize via
  `ah server start --no-access-point-loop`.
- `packaging/macos/com.agent-harbor.server.plist` — LaunchAgent template
  for workstation supervised mode.

### 1.1 REST API surface

The Axum-based REST listener binds at `127.0.0.1` on a free port by
default (overridable with `--rest-host` / `--rest-port` /
`AH_REST_HOST` / `AH_REST_PORT`). Handler modules live under
`crates/ah-rest-server/src/handlers/` and cover sessions, tasks,
workspaces, executors, recordings, agentfs branches, snapshots,
starting points, VM sessions, scheduled tasks, delegated agents, chat
bridges, voice, OAuth, and the platform-bot surfaces (private
platform/ submodule).

The contract is [`REST-Service/API.md`](../specs/Public/REST-Service/API.md);
the OpenAPI assembly lives at
`crates/ah-rest-server/src/handlers/openapi.rs`.

Mock implementations for testing:

- `crates/ah-rest-server/src/bin/mock_server.rs` — scenario-driven mock
  used by `just manual-test-tui-remote-rust-mock` and the Electron
  test harness.
- `webui/mock-server/` — minimal Node.js server for fast Electron CI.
- `crates/ah-scenario-format/` — shared scenario parser + playback
  consumed by the TUI dashboard, the Rust mock server, and the LLM
  API proxy.

### 1.2 Fleet QUIC service

The server's fleet QUIC endpoint (bound via `--fleet-listen`) is what
enrolled executors dial into for the long-lived bidirectional control
channel ("Hello"/"HelloAck" handshake, then `ControlMessage` frames +
`PullRpcRequest` streams). The cert presented to executors is issued by
the same in-process `SvidIssuer` that REST `/executors/enroll` uses, so
an executor that redeems its JWT for an SVID also gets a trust bundle
that validates the fleet QUIC cert (SC3 / SC22-D2 — closes the
SC2-verifier's regression).

Key files:

- `crates/ah-cli/src/agent/access_point.rs::handle_executor_connection`
  — the per-connection driver; runs the Hello/HelloAck handshake on a
  bidi stream and registers the executor into the REST-side
  `ExecutorPresenceRegistry`.
- `crates/ah-rest-server/src/executor_presence.rs` — shared
  `ExecutorPresenceRegistry` the fleet acceptor writes to and the REST
  `/vm-sessions/launch` handler polls.
- `crates/ah-rest-server/src/executor_routing.rs` —
  `StaticExecutorRouter` that owns "session-id → executor-connection"
  routes for pull-RPC dispatch.

### 1.3 ACP gateway

A Unix-domain socket at `ah_acp_bridge::default_uds_path()` accepts
ACP (Agent Client Protocol) JSON-RPC connections from IDEs (Cursor,
Windsurf, the AH TUI / WebUI). Routes them to the appropriate ACP
agent process (configured via `--acp-agent-cmd`, optionally
auto-discovered via `--acp-standard-agents`).

Disable with `--no-acp`; override the socket path with `--acp-sock`.

Code: `crates/ah-cli/src/agent/access_point.rs` (intercept +
relay), `crates/ah-acp-bridge/`, `crates/ah-agents/src/acp.rs`.

### 1.4 Auto-daemonization handoff

`ah` CLI commands discover an already-running server via the PID file.
If no PID file exists (or the recorded PID is stale), they spawn
`ah server start --no-access-point-loop --daemon-child --rest-host …`,
wait up to `DEFAULT_DAEMON_DISCOVERY_TIMEOUT` for the new server's
PID file to materialize, and proceed.

Discovery is read-only for observer commands (`ah session list`,
`ah session show`) — they connect if a server is already running but
do not spawn one themselves, so polling utilities don't accidentally
materialize state.

Code: `crates/ah-daemon/src/client.rs`, `crates/ah-daemon/src/spawn.rs`,
`crates/ah-cli/src/webui.rs`, `crates/ah-cli/src/tui.rs`,
`crates/ah-cli/src/acp.rs`.

### 1.5 PID + control sockets

The PID file (schema and path documented in §"Auto-daemonization"
above) is the single source of truth for "is a server running here and
where". A separate Unix-domain control socket
(`--control-sock`, default
`$XDG_RUNTIME_DIR/agent-harbor/control.sock` on Linux) hosts the
control-plane RPC used by `ah daemon stop`, `ah daemon status`,
the hot-upgrade dance (`--upgrade-from`), and the
`ah server install / uninstall` plist helpers.

### 1.6 Shared `SvidIssuer`

`crates/ah-rest-server/src/enrollment/svid.rs::SvidIssuer` is a small
in-process certificate authority that issues short-lived X.509 leaf
certs for the enrollment workflow. Two consumers, one CA:

- REST `/executors/enroll` issues leaf certs to enrolling executors
  in exchange for a valid JWT bootstrap token (or a verified cloud
  IID — see §3.5 below).
- The fleet QUIC server uses the same issuer to mint its own server
  cert (`build_server_tls_from_shared_issuer`), guaranteeing that
  an enrolled executor's trust bundle validates the fleet endpoint
  it dials back into.

`SvidIssuer::from_pem_materials` accepts an operator-supplied PEM
CA pair for production deployments; in workstation mode the server
mints a self-signed CA persisted under
`$XDG_CONFIG_HOME/agent-harbor/server-identity.{crt,key}`.

---

## 2. `ah server enrollment-agent` — the per-host executor daemon

**Description.** The persistent per-host process that drives session
execution: spawning agent processes, recording PTY + LLM-API + command
traces, materializing workspaces, streaming AHR records and pull-RPC
responses back to whichever server owns the session. One daemon per
host, multiplexing N enrolled servers per
[`Executor-Enrollment.md` §2.2](../specs/Public/Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon).

This is the M1-LR1 enrollment-agent, untouched by the SC2 server
consolidation. On a workstation it auto-spawns and enrolls with the
local server; on a cloud VM it auto-spawns at first boot and enrolls
with the remote server whose URL appears in the in-VM `bootstrap.json`.

**SC32 — Unified RunningAgent surface.** Each spawned agent process is
addressed through the `RunningAgent` trait
([`RunningAgent.md`](../specs/Public/RunningAgent.md)). The daemon
holds `AcpRunningAgent` for ACP agents, `PtyRunningAgent` for TUI
agents, and exposes both behind the same REST endpoints
(`POST /sessions/{id}/input | /model | /permissions/{req_id}`) so the
local server's in-process clients and remote `RemoteRunningAgent`
callers share one wire protocol.

**Spec.** [`Executor-Enrollment.md`](../specs/Public/Executor-Enrollment.md);
[`Cloud-VM-Bootstrap-Wire.md`](../specs/Public/Cloud-VM-Bootstrap-Wire.md)
for the bootstrap handoff.

**Key source files.**

- `crates/ah-cli/src/server/enrollment_agent.rs` — the subcommand
  entrypoint.
- `crates/ah-cli/src/server/enrollment_pool.rs` — the
  `EnrollmentPool` + `ProductionConnector` that drive N parallel QUIC
  connections, one per enrollment, each maintained by a SPIFFE / Files
  / Vault / Exec `IdentityProvider`.
- `crates/ah-cli/src/server/enrollment_ipc.rs` — the local IPC
  sockets agent processes connect to (`task_manager.sock`,
  `notification.sock`).
- `crates/ah-cli/src/server/bootstrap_from_carrier.rs` — the
  one-shot reader that parses the in-VM bootstrap carrier (virtio-fs
  share / cloud-init / fw_cfg / `AH_BOOTSTRAP_PAYLOAD_BASE64` env var
  for the SC10 devcontainer path) and seeds `enrollments.toml`.
- `crates/ah-cli/src/server/in_vm_local_services.rs` — the
  `InVmLocalServices` impl of the `LocalServices` trait the pull-RPC
  dispatcher consumes; this is where in-VM agent spawning + recording
  lives.
- `crates/ah-cli/src/server/pull_rpc_dispatcher.rs` — the pull-RPC
  loop that reads `PullRpcRequest` frames from the server and
  dispatches them through `LocalServices`.
- `crates/ah-cli/src/server/perm_setup.rs`,
  `service_activator.rs`, `drop_privs_exec.rs`,
  `install.rs` — system integration (Unix groups for IPC access,
  systemd/launchd activators, privilege-drop exec, install/uninstall
  of the OS unit).
- `crates/ah-enroll-config/` — the `enrollments.toml` schema +
  registry; mutable, hot-reloaded.
- `crates/ah-identity-provider/` — the SC20-finished pluggable
  `IdentityProvider` (SPIFFE / Files / Vault / Exec).

### 2.1 Multi-server enrollment (one daemon, N enrolled servers)

A single executor host can enroll with multiple servers. All enrollments
are multiplexed inside one daemon process; each enrollment owns its own
QUIC connection, SVID, identity-provider context, and uploader replay
buffer. Records carry an `enrollment` selector that the daemon's router
uses to pick the outbound connection.

Operator surface: `ah enroll install / list / status / pause / resume /
set-default / uninstall`. Implementation:
`crates/ah-cli/src/agent/enroll.rs` +
`crates/ah-enroll-config/`. The OS-unit lifecycle is owned by
`ah enroll daemon {enable,disable,status,restart}` and dispatches via
the SC2 `service_activator.rs` per OS.

### 2.2 In-VM execution

When the host server dispatches an `ExecuteAgent` pull-RPC over the
executor's QUIC connection, the in-VM enrollment-agent's
`InVmLocalServices::execute_agent` spawns the agent under the SAME
recording stack `ah agent start` uses on the host — the SC8 + SC17
realization of the "in-VM looks identical to local" architectural
goal.

The fused recorder is a `PassthroughRecorder` (`crates/ah-recorder/`)
with four observers wired up:

- **PTY recorder** — agent runs under a portable-pty PTY pair; every
  byte of terminal output is captured (`RecData` records).
- **MITM LLM proxy** — `crates/llm-api-proxy/`'s `TlsMitmProxy`
  intercepts the agent's HTTPS to OpenAI / Anthropic / Gemini and
  emits `LlmRequest` records with the full provider-superset
  `TokenUsage` payload. SC17 baked the dev CA into the base image
  (`/usr/local/share/ah-mitm/ca.{pem,fingerprint}` on Linux; System
  keychain on macOS) and wired the recorder env-var injection.
  The actual proxy startup is opt-in via `AH_IN_VM_MITM_ENABLE=1`
  while the SC22-D11 body stabilizes (see "Status" below).
- **Command-trace shim** — `LD_PRELOAD` /
  `DYLD_INSERT_LIBRARIES` library at
  `/usr/local/lib/ah-trace-shim.{so,dylib}` (also SC17-baked)
  intercepts `execve` / `posix_spawn` / file writes at the syscall
  level. Emits `CommandExecuted` records and (the canonical signal)
  triggers AgentFS snapshots when a file-write completes — the only
  moment where the on-disk state precisely matches what the agent
  thinks it just wrote.
- **Session-file watcher** — parses the agent's native JSONL
  (`~/.codex/sessions/...`, `~/.claude/...`) and emits
  `SessionFileEvent` records asynchronously.

The fusion model that correlates these four streams into a coherent
AHR timeline is in
[`AHR-Event-Fusion.md`](../specs/Public/AHR-Event-Fusion.md). The
in-VM-specific seam is in
[`SC8-In-VM-Recording.md`](../specs/Public/SC8-In-VM-Recording.md).

After the agent exits, the in-VM service uploads the local AHR file to
the host server's `POST /api/v1/sessions/{id}/recording/append` via
`ah_daemon::uploader::AhrUploader` — the same uploader the host
recorder uses. From the host's perspective the in-VM session is
indistinguishable from a local one.

**Status.** PTY + session-file + uploader: shipped (SC8). MITM CA bake

- trace-shim bake + recorder env-injection: shipped (SC17). Live MITM
  proxy startup: gated behind `AH_IN_VM_MITM_ENABLE=1`; the production
  body is tracked as SC22-D11. AgentFS snapshot triggering from the
  shim's `FileWritten` events: shipped (SC31) — see §9 below.

### 2.3 Pull-RPC dispatcher

The in-VM daemon services pull-RPC requests over its QUIC connection
back to the host server. The dispatcher
(`crates/ah-cli/src/server/pull_rpc_dispatcher.rs`) reads
`PullRpcRequest` frames from the executor's bidi stream and calls into
the `LocalServices` trait. `InVmLocalServices` implements the eight
methods the host server may need to invoke on a session's executor:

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

The host's REST handlers
(`/api/v1/sessions/{id}/diff`, `/agentfs/branches/{id}/diff`,
`/sessions/{id}/files/...`, `/sessions/{id}/logs`) forward each call
as the corresponding `PullRpcRequest::*` over the session's executor
connection (the `StaticExecutorRouter` maps session-id to
executor-connection at `ExecuteAgent` dispatch time).

---

## 3. Identity & Authentication

The host server is the trust root for everything that talks to it.
SC20 finalized the SC20 charter's "drop into an existing company
cluster" goal: identity sources, human-user authn, route authz, and
the audit trail are now all pluggable rather than SPIFFE-only.

**Spec.** [`Executor-Enrollment.md`](../specs/Public/Executor-Enrollment.md)
§§3.3–3.7; [`Credentials-Integration-Audit.md`](../specs/Public/Credentials-Integration-Audit.md)
(what's wired vs stubbed today);
[`Credentials-Integration-Guide.md`](../specs/Public/Credentials-Integration-Guide.md)
(operator setup walkthroughs).

### 3.1 `IdentityProvider` implementations

`crates/ah-identity-provider/`:

- **SPIFFE** (`spiffe_provider.rs`, feature `spiffe`) — wraps the
  SPIRE Workload API `WorkloadApiClient`; auto-rotates SVIDs;
  enforces `PeerPolicy::SpiffeId`. Production default.
- **Files** (`lib.rs::FilesIdentityProvider`) — PEM cert + key + CA
  bundle on disk; inotify/kqueue watcher hot-reconnects on file
  change; enforces `SanAllowlist` with optional SPKI pins.
- **Vault** (`vault_provider.rs`, feature `vault`) — Vault PKI's
  `pki/issue/<role>`; AppRole / Token / JWT / Kubernetes auth;
  HTTP client, retry, TTL-driven renewal.
- **Exec** (`exec_provider.rs`) — runs an operator-supplied command
  whose stdout contains PEM blocks; refreshes on a fixed interval.

`rotation.rs` provides the rotation manager that drives
`IdentityProvider::watch()` and triggers reconnects with exponential
backoff.

`crates/ah-enroll-config/src/lib.rs::IdentityProviderKind` is the
on-disk discriminator written into `enrollments.toml`. The daemon's
production dispatch (`enrollment_pool.rs::ProductionConnector::connect`)
fully wires SPIFFE-on-Files (via the bootstrap-from-carrier path) and
Files; Vault and Exec dispatch from `enrollments.toml` are tracked as
the SC20 wiring gap in
[`Credentials-Integration-Audit.md` §1.3](../specs/Public/Credentials-Integration-Audit.md#13-production-dispatch-the-gap).

### 3.2 OIDC JWT middleware for human users

`crates/ah-rest-server/src/auth.rs::AuthConfig` ships HS256 JWT
validation today with optional `iss` / `aud` claims and constant-time
API-key comparison. `Claims::roles` / `Claims::email` / `Claims::sub`
are parsed and surfaced for downstream handlers. Tenant isolation
(`crates/ah-rest-server/src/middleware/tenant.rs`) is the only authz
gate enforced today.

OIDC issuer-URL discovery, asymmetric JWKS, and a generic per-route
RBAC engine are tracked in
[`Credentials-Integration-Audit.md` §§2-3](../specs/Public/Credentials-Integration-Audit.md#2-authn-surfaces);
they are the SC20 follow-up items.

### 3.3 RBAC

The chat-room domain has a working RBAC policy
(`crates/ah-rest-server/src/chat_rbac.rs`) used to govern which
operators can install bot integrations in which chat rooms; a generic
per-route RBAC engine for the wider REST surface is the SC20
follow-up tracked in the audit doc. There is no `ah-rbac` crate yet —
`Claims::roles` flows through but no production handler reads it for
an authorization decision.

### 3.4 Audit log

SC20 wired `auth_success` / `auth_failure` events into the AHR sink so
authentication outcomes ride the same pipeline as session events. The
dedicated audit log file (separate from the AHR session log) is a
follow-up tracked alongside the RBAC engine.

### 3.5 Bootstrap-token flow for ephemeral cloud VMs

The §3.5 IdentityProvider model assumes a long-lived host that can run
`spire-agent`. Ephemeral cloud VMs spawned per session take a different
path defined by
[`Cloud-VM-Bootstrap-Wire.md`](../specs/Public/Cloud-VM-Bootstrap-Wire.md)
(the BI1-BI5 + LR\* tracks):

1. Host server mints a short-lived (≤ 15 min, single-use) JWT scoped
   to a specific VM id, tenant, and project. Server renders the
   canonical `BootstrapPayload` (schema_version=1) carrying the
   token + server URL + server SPIFFE id + TLS pin + creator SSH
   pubkey + telemetry ids.
2. The cloud adapter (`crates/ah-cloud-vm/src/<provider>.rs`,
   see §4.2) renders that payload into the provider's first-boot
   carrier — AWS / GCP / Azure / Oracle / Hetzner / DO / OVH user-data
   field, OpenStack config-drive, KubeVirt cloud-init Secret, Nomad
   Template stanza, or the `AH_BOOTSTRAP_PAYLOAD_BASE64` env var
   for the SC10 devcontainer path.
3. At first boot the in-VM `ah server bootstrap-from-carrier`
   (oneshot `ah-bootstrap.service`) reads the carrier, scrubs it
   per [§6 IMDS-leak guards](../specs/Public/Cloud-VM-Bootstrap-Wire.md#6-imds-leak-guards-in-image),
   seeds one row into
   `/var/lib/ah/enrollment-daemon/enrollments.toml`, and signals
   the long-lived `ah-enrollment-daemon.service` to redeem.
4. The enrollment-daemon POSTs the JWT to the server's
   `/api/v1/executors/enroll`; the server's `SvidIssuer` returns
   an X.509 SVID + trust bundle.
5. From here the daemon's QUIC connection to the server's fleet
   endpoint is the only credential surface; the JWT is discarded.

Cloud-native IID (Instance Identity Document) is preferred where
available — the in-VM agent fetches the cloud's signed identity
(AWS IMDSv2, GCP metadata, Azure managed identity) and posts it
instead of the JWT, removing the token from the trust path.
Implemented today: AWS / GCP / Azure verifiers (SC13). OCI / K8s
projected ServiceAccount / Nomad workload identity verifiers are
tracked as [`Accumulated-Followups.md` §4.1](../specs/Public/Accumulated-Followups.md#41-iid_oci-k8s_projected_token-nomad_workload_identity-enrollment-handlers).

---

## 4. Sandbox substrates — the `VmOrchestrator` trait

The pluggable substrate layer for "where does the agent actually
execute". One trait — `ah_vm::VmOrchestrator`
(`crates/ah-vm/src/orchestrator.rs`) — covers VM CRUD, start/stop,
mounts, snapshots, and the SC4 additions
(`finalize_as_image`, `suspend_to_image`, `image_digest`). Per the
SC4 spec review (2026-06-12) there is **no** parallel "recipe backend"
trait — recipe execution is a _driver on top of_ `VmOrchestrator`,
not a parallel hierarchy.

The SC7 ExecuteAgent dispatcher, the SC2 VM session launcher, and the
SC4 recipe driver all consume the same trait. New substrates need only
implement it; the rest of the stack does not change.

### 4.1 Local VMs

`crates/ah-vm/src/backends/`:

- **Tart** (`tart.rs`) — macOS native; the production path for macOS
  workstation development.
- **Lima** (`lima.rs`) — macOS / Linux QEMU+Lima wrapper.
- **QEMU** (`qemu_kvm.rs`) — Linux KVM passthrough.
- **(reserved)** UTM, Hyper-V — planned for Windows / macOS parity.

The macOS dev image (Tart) is built via
`scripts/dev-vm/build-tart-image.sh`; in-VM bootstrap stages live under
`scripts/dev-vm/stages/`.

### 4.2 Cloud VMs

`crates/ah-cloud-vm/` (SC13, shipped). Nine adapters, one trait
(`CloudOrchestrator` extending `VmOrchestrator` with
`create_vm_with_bootstrap`, `list_regions`, `describe_quota`,
`upload_image`). Each adapter is a sub-module:

| Module                                   | Cloud          | Orchestrator id |
| ---------------------------------------- | -------------- | --------------- |
| `crates/ah-cloud-vm/src/aws.rs`          | AWS EC2        | `aws-ec2`       |
| `crates/ah-cloud-vm/src/gcp.rs`          | GCP Compute    | `gcp-compute`   |
| `crates/ah-cloud-vm/src/azure.rs`        | Azure VM       | `azure-vm`      |
| `crates/ah-cloud-vm/src/oci.rs`          | Oracle Compute | `oci-compute`   |
| `crates/ah-cloud-vm/src/hetzner.rs`      | Hetzner Cloud  | `hetzner-cloud` |
| `crates/ah-cloud-vm/src/digitalocean.rs` | DigitalOcean   | `digitalocean`  |
| `crates/ah-cloud-vm/src/ovh.rs`          | OVH Cloud      | `ovh-cloud`     |
| `crates/ah-cloud-vm/src/openstack.rs`    | OpenStack      | `openstack`     |

Each renders the BI1 `BootstrapPayload` into its provider's native
first-boot carrier per
[`Cloud-VM-Bootstrap-Wire.md`](../specs/Public/Cloud-VM-Bootstrap-Wire.md);
each ships with an in-process `mock_http::MockServer`-driven
integration suite verifying the REST wire shape. Live round-trips are
gated behind `--features live-<cloud>`; the live-cloud lane runs
out-of-band of normal CI.

Server-side: `crates/ah-rest-server/src/enrollment/iid.rs` carries
the AWS / GCP / Azure IID verifiers that route incoming
`iid_aws` / `iid_gcp` / `iid_azure` enrollment requests through the
respective cloud's signing-key validation.

### 4.3 Container-native (Kubernetes, KubeVirt, Nomad)

SC14, shipped. Same `VmOrchestrator` trait, cluster-native substrates:

- **Kubernetes Pod** (`crates/ah-cloud-vm/src/kubernetes.rs`,
  id `kube-pod`) — POSTs a `Secret` holding the base64
  `BootstrapPayload`, then a `Pod` with an init container that runs
  `ah server bootstrap-from-carrier` reading
  `AH_BOOTSTRAP_PAYLOAD_BASE64` via `secretKeyRef`. Container-only;
  for KVM-backed isolation use the KubeVirt adapter below.
- **KubeVirt VMI** (`crates/ah-cloud-vm/src/kubevirt.rs`,
  id `kubevirt`) — POSTs a `Secret` holding the cloud-init blob,
  then a `VirtualMachineInstance` under
  `apis/kubevirt.io/v1` that references the secret via
  `cloudInitNoCloud.userDataSecretRef`. `containerDisk` source is
  `ghcr.io/agent-harbor/cloud-vm-base-<arch>`. This is the
  cluster-native path for true KVM-backed VMs (needed for
  trace-recording at the syscall level).
- **Nomad** (`crates/ah-cloud-vm/src/nomad.rs`, id `nomad-job`) —
  POSTs to `/v1/jobs` with a Template stanza embedding
  `AH_BOOTSTRAP_PAYLOAD_BASE64` as an env var. Dispatches via
  `docker` / `qemu` / `raw_exec` drivers based on `NOMAD_DRIVER`.

The full SC14 spec is the
[`Cloud-VM-Adapters.md`](../specs/Public/Cloud-VM-Adapters.md) +
[`Cloud-VM-Adapters.status.md`](../specs/Public/Cloud-VM-Adapters.status.md)
pair.

### 4.4 Devcontainers (Docker / Podman)

SC10, shipped. The pre-SC10 devcontainer path used a dual-REST hop
(host daemon → in-container `ah webui` → in-container REST handler);
SC10 retired that and routes everything through the SAME pull-RPC
topology as VMs.

- `crates/ah-vm/src/backends/docker.rs` —
  `DockerOrchestrator` implementing `VmOrchestrator`. The Podman shim
  reuses this module via a different binary name.
- `crates/ah-vm-recipe/src/schema.rs::BaseKind { Vm, Devcontainer }`
  — the recipe-level discriminator (default `Vm`).
- `crates/ah-cli/src/agent/devcontainer_session_launcher.rs` —
  the `VmSessionLauncher` impl for the devcontainer substrate; builds
  the BI1 `BootstrapPayload`, base64-encodes it, runs
  `docker run -e AH_BOOTSTRAP_PAYLOAD_BASE64=…`.
- `crates/ah-cli/src/server/bootstrap_from_carrier.rs` — handles
  `CarrierKind::ContainerEnv` (reads
  `AH_BOOTSTRAP_PAYLOAD_BASE64` before scanning canonical §4 carrier
  paths); `trigger_enrollment_daemon` execs
  `ah server enrollment-agent` as a child when `systemctl` isn't
  available (the container case).
- `scripts/dev-vm/stages/devcontainer-install-ah-daemon.sh` — recipe
  stage that installs `ah` into the image plus a tini/supervisor
  config that auto-runs `ah server bootstrap-from-carrier` at
  container boot.

The legacy `ah agent start --sandbox-type devcontainer` dual-REST hop
is gone (commit `ae7bba240` removed `run_in_devcontainer`).

---

## 5. Image build pipeline

The declarative replacement for the per-project hand-rolled shell
pipeline. SC4 (`ah vm` CLI tree + `ah-vm-recipe` crate) shipped the
core; SC11 added Docker dispatch; SC22 added the operator polish
(`promote`, `shell`, `import`, `gc` with `--older-than`); SC27 + SC28
landed the two-flavour split for Layer 2.

**Spec.** [`Project-VM-Recipes.md`](../specs/Public/Project-VM-Recipes.md).

### 5.1 The layered model

| Layer | Built by                                             | Cached at                                                 | Owned by                     |
| ----- | ---------------------------------------------------- | --------------------------------------------------------- | ---------------------------- |
| 1     | OS vendor / cloud (out of AH scope)                  | Vendor                                                    | Vendor                       |
| 2     | `ah-vm-image-templates` flake + Packer + Dockerfile  | `${data_dir}/agent-harbor/layer2-cache/` + GHCR + AMI/etc | AH release pipeline          |
| 3     | `ah vm build --recipe <project>/.ah/vm-recipe.toml`  | `${data_dir}/agent-harbor/vm-recipe-cache/index.json`     | The project                  |
| 4     | `ah vm starting-point` (per-session materialization) | `${data_dir}/agent-harbor/starting-points/<digest>`       | Session-Starting-Points spec |

Layer 3 is the focus of SC4-SC11-SC22; the cache key composition is
the deterministic-rebuild contract per
[`Project-VM-Recipes.md` §_Cache key composition_](../specs/Public/Project-VM-Recipes.md#cache-key-composition).
The key combines: base image content digest, recipe TOML hash, every
stage's input glob blob-sha256, every secret/host*file's
\_non-secret* metadata, and `ah --self-digest` (the SHA-256 of the
running `ah` binary itself, so a binary rebuild perturbs the key).

### 5.2 Two flavours per layer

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
[`Linux-Build-Host-Required-Work.md` §§3-5](../specs/Public/Linux-Build-Host-Required-Work.md);
they require a Linux build host with substantial disk.

### 5.3 Recipe format + `ah vm build`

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
- `src/docker.rs` — the Docker dispatch path for `BaseKind::Devcontainer`.

`crates/ah-cli/src/vm/recipe.rs` — the CLI subcommand tree:
`ah vm build [--recipe …] [--from-stage <NAME>] [--keep-on-failure]`,
`ah vm rebuild`, `ah vm shell <image>`, `ah vm import <artifact>`,
`ah vm gc [--older-than <DURATION>]`, `ah vm promote <image> <tag>`,
`ah vm inspect <image>`, `ah vm push <image>`,
`ah vm starting-point` (per-session Layer 4 materialization), and the
top-level `ah --self-digest`.

### 5.4 Starting-point production

`ah vm starting-point` produces a Layer 4 artifact from a Layer 3 image

- a session's workspace + branch state. The session-starting-points
  contract lives in
  [`Session-Starting-Points.md`](../specs/Public/Session-Starting-Points.md);
  the implementation entry point is
  `crates/ah-starting-point/`.

---

## 6. AHR recording — the recorder + uploader pipeline

The Agent Harbor Recording (AHR) format is a compressed binary log of
all events produced during a session. One AHR file per session; the
ground truth for replay and review.

**Spec.** [`AHR-Event-Fusion.md`](../specs/Public/AHR-Event-Fusion.md)
(observer fusion model);
[`ah-agent-record.md`](../specs/Public/ah-agent-record.md)
(`ah agent record` CLI).

**Key source files.**

- `crates/ah-recorder/` — the recorder engine
  (`PassthroughRecorder`, observer fusion buffer, AHR writer).
- `crates/ah-recorder/src/passthrough_recorder.rs` — the multi-observer
  PTY wrapper consumed by both the host's `ah agent record` and the
  in-VM `InVmLocalServices::execute_agent`. In SC32 the recorder is
  surfaced through `PtyRunningAgent`
  ([`RunningAgent.md`](../specs/Public/RunningAgent.md)) so the same
  REST endpoints that drive ACP agents also drive PTY-recorded ones.
- `crates/ah-daemon/src/uploader.rs::AhrUploader` — the streaming
  uploader; batches `EncodedFrame`s, POSTs to
  `/api/v1/sessions/{id}/recording/append` with exponential-backoff
  retry, writes `.uploaded` sidecar markers so a restart resumes from
  the last acknowledged sequence.
- `crates/ah-rest-server/src/handlers/recording.rs` — host ingest;
  feeds the `RecordingAggregator` shared with local recordings.
- `crates/ah-rest-server/src/quic_recording_ingest.rs` — the QUIC
  push path the host uses to feed in-VM frames into the same
  aggregator.

### 6.1 Multi-observer fusion

Four independent observers produce records at different times for the
same agent action:

```
t0  LLM proxy        → tool_use parsed from API response
t1  agent executes the tool
t2  trace shim       → write() syscall intercepted
t3  trace shim       → file close detected → SNAPSHOT TRIGGER
t4  session watcher  → tool_result observed in JSONL
```

`crates/ah-recorder` fuses these into a single AHR timeline so that
each snapshot is precisely correlated with the session event that
triggered it. The trace shim is the primary snapshot trigger because
it knows exactly when the filesystem mutation completes.

`LlmRequest` records carry the full provider-superset `TokenUsage`
payload (OpenAI / Anthropic / Gemini fields plus the raw provider
usage JSON for forward compatibility) so usage reporting can be
computed directly from AHR records without per-provider readers.

### 6.2 In-VM recording with upstream upload

When the recorder runs inside a VM/container (per §2.2), the AHR file
is written locally first
(`/var/lib/ah/recordings/<session_id>/events.ahr`) and then streamed
to the host via `AhrUploader::enqueue` → POST to
`/api/v1/sessions/{id}/recording/append`. The host's session store
ingests the frames into the same `RecordingAggregator` used for local
recordings; from the SSE / Task Details perspective the session is
indistinguishable from a local one.

Session-id linkage: the host mints the session id at
`vm-sessions/launch` time and passes it back to the in-VM service
inside the `ExecuteAgentRequest` envelope.

### 6.3 Snapshot triggering

The shim's `FileWritten` event is the canonical trigger for AgentFS
snapshots — the only moment where the on-disk state precisely matches
what the agent thinks it just wrote. Snapshot creation is dispatched
through the AgentFS daemon (§9). End-to-end shim-to-snapshot wiring is
the
[`Accumulated-Followups.md` §1.2](../specs/Public/Accumulated-Followups.md#12-snapshot-trigger-filewritten--agentfs-snapshot)
follow-up item.

---

## 7. Web UI / TUI / Electron GUI clients

### 7.1 TUI Dashboard

Terminal-based dashboard for launching and monitoring agent tasks,
integrated with terminal multiplexers (tmux, zellij, screen). Provides
a task-centric interface with real-time activity streaming and
keyboard-driven navigation.

**Spec.** [`TUI-PRD.md`](../specs/Public/TUI-PRD.md).

**Key source files.**

- `crates/ah-tui/` — main TUI implementation using Ratatui.
- `crates/ah-tui-multiplexer/` — multiplexer integration layer.
- `crates/ah-mux/` — low-level multiplexer abstractions.

**Manual testing.**

- `just run-mock-tui-dashboard` — fully synthetic data via mock TaskManager.
- `just manual-test-tui [--repo NAME] [--fs TYPE]` — full TUI against an
  example repo in the test filesystem.
- `just manual-test-tui-remote [--mode {rest,mock,typescript-mock}]
[--scenario NAME] [--scenario-speed 0.5]` — remote-mode harness that
  boots a REST or mock server, seeds demo data, and attaches the
  dashboard via `ah tui --remote-server …`.

**Communication.** Local mode uses `LocalTaskManager` from `ah-core`
(which talks to the local server through the unified REST API in the
post-SC2 world; the legacy direct-SQLite path is being phased out).
Remote mode uses the REST client. Multiplexers are driven via
`ah-mux` traits.

### 7.2 Multiplexers

Terminal multiplexers that provide the windowing environment for agent
sessions. Supported: tmux, Zellij, GNU Screen, iTerm2, Kitty, WezTerm,
Ghostty, Tilix, Windows Terminal, Vim/Emacs splits, and other terminal
apps with split-pane capabilities.

**Spec.** [`Terminal-Multiplexers/TUI-Multiplexers-Overview.md`](../specs/Public/Terminal-Multiplexers/TUI-Multiplexers-Overview.md).

**Key source files.**

- `crates/ah-mux/` — trait definitions.
- `crates/ah-mux/src/<multiplexer>.rs` — backend implementations.

Multiplexer detection: `ah health`. Operation: exercised in
`just manual-test-tui`.

### 7.3 Agent Activity TUI (`ah tui acp-client`)

A structured activity view for ACP-compliant agents: tool use, file
edits, command execution, agent thoughts. Operates in production mode
(spawns a real ACP agent and renders activity) and in two testing
modes (scenario playback and full-stack via `just
manual-test-agent-start`).

**Spec.** [`ACP.md`](../specs/Public/ACP.md).

**Key source files.**

- `crates/ah-tui/src/acp_client.rs` — ACP client TUI.
- `crates/ah-tui/src/bin/mock_agent_session.rs` — mock agent session
  viewer.
- `crates/ah-agents/src/acp_session.rs` — ACP session management.
- `crates/ah-agents/src/tui_session.rs` — TUI session configuration.

Execution modes:

1. **Production** — launched automatically by `ah agent start --agent
acp` (via ACP executor). Spawns the actual ACP agent binary.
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

### 7.4 WebUI

Browser-based interface for task creation, monitoring, and management.
SolidJS-based; real-time activity streaming via SSE; IDE integration
launchers (VS Code, Cursor, Windsurf).

**Spec.** [`WebUI-PRD.md`](../specs/Public/WebUI-PRD.md).

**Key source files.**

- `webui/` — the SolidJS application.
- `crates/ah-rest-client/` — typed API client used by Electron and
  internal Rust callers; the WebUI uses the same OpenAPI but
  generates its own TypeScript client.

**Communication.** All operations go through the unified server's REST
API + SSE / WebSocket subscriptions. Post-SC2 the WebUI no longer
talks to a separate `ah webui` daemon — `ah webui` is now a thin
discovery+attach helper that ensures the unified server is running
and prints its REST URL.

### 7.5 Electron GUI

Cross-platform Electron application wrapping the WebUI with system
tray, custom URL scheme handling (`agent-harbor://`), and native
notifications.

**Spec.** [`Agent-Harbor-GUI.md`](../specs/Public/Agent-Harbor-GUI.md).

**Key source files.**

- `electron-app/` — the Electron application with Node.js build
  system.
- `electron-app/src/main/index.ts` — main process (window management,
  IPC).
- `electron-app/src/main/browser-automation/` — browser automation
  adapters.
- `apps/macos/AgentHarbor/` — macOS-specific SwiftUI host app.

**Backend selection.**

| Target                            | Backend                                               | Purpose                                      |
| --------------------------------- | ----------------------------------------------------- | -------------------------------------------- |
| `manual-test-electron-production` | `ah webui` (real REST + embedded WebUI)               | Production-like testing with full stack      |
| `manual-test-electron`            | Rust mock server (`ah-rest-server --bin mock_server`) | Scenario playback for deterministic behavior |
| `electron-test-integration`       | Minimal mock server (`webui/mock-server/`)            | Fast CI; HTML + `/health` endpoint only      |
| `electron-dev`                    | External server                                       | Development with hot-reload WebUI            |

**PID-file coordination.** Electron locates the running server via the
SC2 `server.pid` file (with `daemon.pid` symlink as the back-compat
shim). The PID file carries the REST port; Electron does NOT
hardcode 3001.

**Bundled CLI.** In production, the `ah` binary is at
`Contents/Resources/cli/ah-<arch>` and the Electron app shells out to
it for everything (the SC2 unified server is just `ah server start`
with the right flags).

---

## 8. Commercial platform layer (the `platform/` submodule)

The `platform/` directory is a private git submodule shipping the
commercial platform layer that talks to the open-source `ah` CLI via
the same REST API the WebUI / TUI / Electron consume. The two halves
are deployed together (`ah server start` hosts both the open-source
REST surface and the platform-bot surfaces) but architecturally
separate.

**Spec.** [`Platform-Commercial.md`](../specs/Public/Platform-Commercial.md);
[`Platform-Login-and-Credential-Sync.md`](../specs/Public/Platform-Login-and-Credential-Sync.md).

**Crates** (under `platform/crates/`):

- `ah-auth` — authentication primitives: JWT, OAuth, password hashing,
  rate limiting, token management.
- `ah-billing` — Stripe integration: checkout, webhooks, usage
  metering, dunning.
- `ah-platform-api` — HTTP API: auth, executor, team, org, and
  invitation handlers with middleware.

**TypeScript surface** (under `platform/src/`):

- `viewmodel/` — view-models for admin, auth, billing, onboarding,
  security, teams.
- `stories/` — Storybook stories for admin, auth, onboarding, portal.
- `nav/` — platform navigation items.

### 8.1 Credentials management + sync

Per [`Credentials-Management.md`](../specs/Public/Credentials-Management.md)
the open-source `ah credentials` command manages third-party agent
tokens (Codex / Claude / Cursor / Gemini). The platform layer adds
multi-tenant sync — a developer logs into the platform once and their
local `ah credentials store` is synced to other workstations through
the commercial cloud.

The integration audit + guide
([`Credentials-Integration-Audit.md`](../specs/Public/Credentials-Integration-Audit.md),
[`Credentials-Integration-Guide.md`](../specs/Public/Credentials-Integration-Guide.md))
are the SC20 deliverables that document what's wired today and how an
operator drops AH into an existing IdP/PKI/RBAC stack.

### 8.2 Multi-tenant access point

The same `ah server start` process, with platform credentials
configured, exposes the multi-tenant platform API. Tenant isolation is
enforced by
`crates/ah-rest-server/src/middleware/tenant.rs` and the
per-handler tenant scope checks.

### 8.3 Telemetry + observability

Bot tokens are encrypted at rest (`AH_TOKEN_ENCRYPTION_KEY_PATH` →
`crates/ah-bot-manager/src/...::TenantDataKeyManager`). The
tray-metrics SSE feed
(`crates/ah-rest-server/src/tray_metrics.rs`) carries aggregate
active-agent and token-rate data for the GUI tray icon.

---

## 9. AgentFS Daemon

Core filesystem service that provides cross-platform filesystem
snapshots, per-process mounting, and overlay filesystem capabilities.
Implements copy-on-write snapshots, writable branches from snapshots,
and process-scoped filesystem views. On macOS, integrates with the
AgentFS interpose shim for zero-overhead data I/O while maintaining
overlay semantics through API interposition.

**Spec.** [`AgentFS/AgentFS.md`](../specs/Public/AgentFS/AgentFS.md);
[`AgentFS/macOS-FS-Hooks.md`](../specs/Public/AgentFS/macOS-FS-Hooks.md).

**Key source files.**

- `crates/agentfs-core/` — core Rust library implementing filesystem
  logic, snapshots, and branch management.
- `crates/agentfs-daemon/` — daemon service that manages filesystem
  state and provides control-plane APIs.
- `crates/agentfs-interpose-shim/` — macOS interposition library that
  hooks filesystem APIs for zero-overhead I/O.
- `crates/agentfs-fuse-host/` — Linux FUSE host.
- `crates/agentfs-winfsp-host/` — Windows WinFsp host.
- `crates/agentfs-fskit-host/` — macOS FSKit host.
- `crates/agentfs-interpose-e2e-tests/` — end-to-end testing for
  interposition functionality.

**Testing.**

- `just test-daemon-integration` — daemon integration tests.
- `just test-fuse-basic <mountpoint>` — manual FUSE mounting.

**Communication.**

- **Agent starter / in-VM services:** request filesystem snapshots and
  branch creation for workspace isolation.
- **Interpose shim (macOS):** CFMessagePort for control-plane;
  SCM_RIGHTS file-descriptor passing for data-plane bypass.
- **Platform glue:** Linux uses FUSE; Windows uses WinFsp; macOS uses
  FSKit + optional interposition.
- **Backstore management:** provisions RAM disks or host filesystem
  directories for upper-layer storage.
- **Snapshot export:** native ZFS/BtrFS/ReFS where available; falls
  back to selective file copying.

**Status note.** SC31 closes the in-VM AgentFS gap. The SC27 Family
A (NixOS) + Family B (Ubuntu) Layer-2 base images, the three SC28
devcontainer base flavours, and the Tart macOS image all bake
`agentfs-daemon` and start it at boot on
`/var/lib/agentfs-daemon/agentfs.sock` (NixOS module
`nix/nixos-modules/agentfs-daemon.nix`; Ubuntu systemd unit
`packaging/sc27-base-images/ubuntu/agentfs-daemon.service`;
devcontainer entrypoint shim forks the daemon when the binary is
present). `InVmLocalServices::execute_agent` instantiates an
`AgentFsProvider` per session (kind chosen from
`ExecuteAgentRequest.fs_snapshots`), pivots the agent's cwd to the
branch's `/branches/<id>/...` exec path, and threads an
`AgentFsSnapshotTrigger` into the SC17 command-trace shim handler so
each `FileWrite` event captures a CoW snapshot — completing the
`AHR-Event-Fusion.md` §Design primary trigger contract and closing
[`Accumulated-Followups.md` §1.2](../specs/Public/Accumulated-Followups.md#12-snapshot-trigger-filewritten--agentfs-snapshot).
The dispatcher's `LocalServices` methods (`read_branch_file`,
`branch_diff`, `branch_status`, …) now consult `agentfs_sessions`
first so they operate on the live CoW overlay; sessions without an
AgentFS branch retain the SC21-D3 git-backed fallback.

---

## 10. Developer dogfood — `.ah/vm-recipe.toml`

agent-harbor is the first consumer of the SC4 recipe framework: this
repo's own `.ah/vm-recipe.toml` (plus `.ah/devcontainer-recipe.toml`
and `.ah/devcontainer-recipe-ubuntu.toml`) produces the dogfood
Layer-3 image `ah-macos-tahoe-agent-harbor` via `ah vm build`.

The single bootstrap stage
(`scripts/dev-vm/stages/agent-harbor-bootstrap.sh`) clones the repo
from a host share, initializes the `platform` submodule via `file://`,
sanity-checks `ah --version`, and probes for codex/claude/cursor-cli.
The previously hand-rolled `scripts/dev-vm/m7-dogfood.sh` will be
retired once the deferred stages (nix-develop warmup, FSKit extension
setup, cargo build --tests) are reintroduced as separate `[[stage]]`
blocks against an LR3 base image carrying the agentic-toolchain
closure.

The SC6 demo
(`ah codex --sandbox vm --project-image ah-macos-tahoe-agent-harbor`)
is the public proof of the end-to-end loop.

**What the TUI sees.** Once SC32 lands fully, the TUI's session view
holds a `RemoteRunningAgent`
([`RunningAgent.md`](../specs/Public/RunningAgent.md)) against the
local daemon's REST API. Whether the agent is running in-process, in
a devcontainer, or in an LR3 VM is invisible to the TUI: the same
`send_input` / `subscribe_events` / `stop` calls work end-to-end.

---

## Log Files and Debugging

### Manual testing scripts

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

### Remote manual-mode troubleshooting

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

### Mock TUI Dashboard

- **Trace logs:** `tests/tools/mock-tui-dashboard/tui-mvvm-trace.log`
  (when `RUST_LOG` is set).

### WebUI automated tests

- **Test logs:** `webui/e2e-tests/test-results/logs/test-run-*/`
  directories.
- **Analysis command:** `just webui-test-failed`.

### `ah` CLI command logs

- **Linux:** `~/.local/share/agent-harbor/agent-harbor.log`
- **macOS:** `~/Library/Logs/agent-harbor.log`
- **Windows:** `%APPDATA%\agent-harbor\agent-harbor.log`

### `ah` server PID file (SC2)

- **Linux:** `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/server.pid`
- **macOS:** `~/Library/Application Support/agent-harbor/server.pid`
- **Windows:** `%LOCALAPPDATA%\agent-harbor\server.pid`

A `daemon.pid` symlink at the legacy path is also written during the
deprecation window (removal tracked as SC7).

### `ah` CLI database / state

- **Linux:** `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/state.db`
  (or `$AH_HOME/state.db` if `AH_HOME` is set).
- **macOS:** `~/Library/Application Support/agent-harbor/state.db`
  (or `$AH_HOME/state.db`).
- **Windows:** `%LOCALAPPDATA%\agent-harbor\state.db` (or
  `$AH_HOME/state.db`).

### Live log monitoring

- `ah session logs -f` — follow live session logs in real time.

---

## Retired components (appendix)

Components that existed in earlier drafts and were retired during the
SC1-SC29 work. Listed here so existing references resolve to a
canonical replacement.

| Retired                                                              | Replaced by                                                                                                    | When                                             |
| -------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ------------------------------------------------ |
| `ah daemon serve` (separate REST process)                            | `ah server start` (unified)                                                                                    | SC2 (alias for 1 release; SC7 removes the alias) |
| `daemon.pid` PID file path                                           | `server.pid` (symlink-back-compat during deprecation)                                                          | SC2 / SC7                                        |
| Devcontainer dual-REST hop (`run_in_devcontainer`)                   | Unified pull-RPC topology via `devcontainer_session_launcher`                                                  | SC10 (commit `ae7bba240`)                        |
| Cross-compile lane `scripts/cross-compile/aarch64-linux.sh` for SC15 | SC27 Family A NixOS base image (built from this repo's flake)                                                  | SC27 (script kept for ad-hoc use)                |
| Parallel `RecipeBackend` trait (proposed pre-SC4)                    | Default methods on `VmOrchestrator` (`finalize_as_image`, `image_digest`, `suspend_to_image`)                  | SC4 spec review 2026-06-12                       |
| SC11 single Layer-2 devcontainer (Ubuntu+Nix hybrid)                 | SC28 two-flavour split (`nixos`, `ubuntu`); hybrid kept as `agent-harbor-nix-on-ubuntu-base` deprecation alias | SC28                                             |
| LR4 `ah server start` access-point + `ah daemon` separate REST       | SC2 single `ah server start` hosting REST + fleet QUIC + ACP + recording + tray                                | SC2 / SC22                                       |

---

## See also

### SC plan + status indices

- [`AH-Server-Consolidation.plan.org`](../specs/Public/AH-Server-Consolidation.plan.org) —
  the master SC1-SC29 tracking plan and per-milestone test matrix.
- [`Linux-Build-Host-Required-Work.md`](../specs/Public/Linux-Build-Host-Required-Work.md) —
  SC29 consolidated index of deferrals that need a Linux build host.
- [`Accumulated-Followups.md`](../specs/Public/Accumulated-Followups.md) —
  SC29 catalogue of host-portable follow-ups.
- [`SC16-Stabilization-Report.md`](../specs/Public/SC16-Stabilization-Report.md) —
  SC17-SC26 reconciliation closeout.

### Architectural specs

- [`REST-Service/API.md`](../specs/Public/REST-Service/API.md) —
  REST + single-topology contract.
- [`Auto-Daemonization.md`](../specs/Public/Auto-Daemonization.md) —
  on-demand spawn + idle shutdown + PID-file schema.
- [`Executor-Enrollment.md`](../specs/Public/Executor-Enrollment.md) —
  multi-server enrollment + IdentityProvider model.
- [`Cloud-VM-Bootstrap-Wire.md`](../specs/Public/Cloud-VM-Bootstrap-Wire.md) —
  BootstrapPayload + per-cloud carrier mapping.
- [`Cloud-VM-Adapters.md`](../specs/Public/Cloud-VM-Adapters.md) +
  [`Cloud-VM-Adapters.status.md`](../specs/Public/Cloud-VM-Adapters.status.md) —
  the 9 cloud adapters + Kubernetes / KubeVirt / Nomad.
- [`Cloud-VM-Base-Images.md`](../specs/Public/Cloud-VM-Base-Images.md) —
  Layer-2 image lifecycle + two-flavour split.
- [`Project-VM-Recipes.md`](../specs/Public/Project-VM-Recipes.md) —
  recipe TOML + `ah vm build` driver.
- [`Nix-Devcontainer/Devcontainer-Design.md`](../specs/Public/Nix-Devcontainer/Devcontainer-Design.md) —
  devcontainer layered model.
- [`SC8-In-VM-Recording.md`](../specs/Public/SC8-In-VM-Recording.md) —
  in-VM recording stack.
- [`AHR-Event-Fusion.md`](../specs/Public/AHR-Event-Fusion.md) —
  multi-observer fusion model.
- [`Credentials-Management.md`](../specs/Public/Credentials-Management.md) +
  [`Credentials-Integration-Audit.md`](../specs/Public/Credentials-Integration-Audit.md) +
  [`Credentials-Integration-Guide.md`](../specs/Public/Credentials-Integration-Guide.md) —
  the SC20 credentials surface.
