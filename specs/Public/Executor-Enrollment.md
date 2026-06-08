# AH Server Executor Enrollment

## 0) Terminology / Glossary

- **Client** — the user running the `ah task` command (and optionally opening an SSH session through the server).
- **Server** — the central service running `ah server` (address supplied to clients/executors via the `remote-server` option).
- **Executors** — machines executing `ah executor enroll` (also pointed at the same `remote-server`).

---

## 1) Goals & Requirements

We’re building a Nomad‑like system with a **single public server** that everything dials into. We need:

1. **Executor connectivity (egress‑only):** Each executor connects _outbound_ to the server, stays connected, and exposes internal capabilities (SSH, task execution).
2. **Client can SSH into workers via the server:** External users (the "client" running `ah task` or an ops shell) reach **executors' SSH** _through_ the server, ideally over **HTTPS :443** (HTTP CONNECT or WebSocket), so firewalls are simple.
3. **Server‑initiated commands (RPC):** The server can issue RPC‑like commands to executors.
4. **Sophisticated placement:** Server is scheduling‑aware (executor resources/labels/affinity); tasks are directed to specific executors.
5. **Strong auth & encryption:** Mutual authentication for executors↔server; authenticated, authorized clients; defense‑in‑depth.
6. **Rust‑first implementation**, with a browser terminal option.

Out of scope here: observability/metrics. (We’ll add later.)

---

## 2) High‑Level Architecture

### 2.1 Components

- **aw‑serve (server)**
  - Listens on **HTTPS :443**.
  - Terminates user auth (OIDC/JWT and/or mTLS) and exposes two ingress paths:
    - **HTTP CONNECT tunnel**: native SSH clients can tunnel to a specific executor's SSH.
    - **WebTransport endpoint (with WebSocket fallback)**: browser terminal to an executor.

  - Maintains a **long‑lived secure transport** to each executor.
  - Runs the **scheduler/placement** and **RPC control plane**.

- **aw‑agent (executor)**
  - Performs **workload attestation** and obtains a short‑lived **SPIFFE X.509 SVID**.
  - Establishes a persistent **secure transport** to aw‑serve (egress only).
  - Hosts an internal **SSH server** (system `sshd`) and executes tasks.

- **ah CLI (client)**
  - For tasks: calls `ah server`'s [REST-Service/API.md](REST-Service/API.md) to submit work.
  - For SSH: either uses **HTTP CONNECT** via standard `ssh` `ProxyCommand`, or uses the **web UI** with a terminal emulator.

### 2.2 Transports at a glance

- **Executor ↔ Server:** QUIC (UDP/443) via `quinn`, with **mTLS** using SPIFFE SVIDs. Multiplex **many independent streams** (control/RPC/tunnels) over one connection.
- **Client ↔ Server:** HTTPS (TCP/443). Two modes:
  - **HTTP CONNECT** (H1/H2) → byte‑for‑byte SSH tunnel to an executor's local `sshd`.
  - **WebTransport/WebSocket** → server‑side SSH client to the executor; browser gets a PTY stream.

---

## 3) Identity & Authentication (SPIFFE/SPIRE + OIDC)

### 3.1 Identities

- **aw‑agent (executor) identity:** `spiffe://<org>/ah/agent/<node-id>`
- **aw‑serve identity:** `spiffe://<org>/ah/serve`
- **Human clients (ah CLI / web):** OIDC (JWT) or enterprise mTLS. We _can_ also support SPIFFE for internal service users.

### 3.2 SPIRE deployment (managed via NixOS modules)

- **spire‑server** runs in our control environment; issues SVIDs under `spiffe://<org>/...`.
- **spire‑agent** runs on every executor and on the server host; exposes the **Workload API** over a Unix socket.
- **Node attestors:** pick per environment (e.g., `x509pop`, cloud IID, or k8s).
- **Workload attestors:** match the aw‑agent and aw‑serve binaries/UIDs or cgroups.

### 3.3 mTLS policy

- **Executor→Server:** aw‑agent presents `spiffe://<org>/ah/agent/*`; aw‑serve verifies and authorizes. The **SPIFFE ID becomes the executor's canonical ID**.
- **Server→Executor:** aw‑serve presents `spiffe://<org>/ah/serve`; aw‑agent validates to prevent MITM.

### 3.5 Pluggable Identity Providers (SPIFFE‑first)

While SPIFFE via the SPIRE Workload API is the production default, the agent supports a pluggable identity provider interface so operators can bring their own PKI without code changes. SPIFFE remains first‑class and easiest to use; alternatives must still enforce peer verification.

Provider interface (conceptual):

```rust
struct TlsMaterials { client: rustls::ClientConfig, server_id_policy: PeerPolicy }

#[async_trait]
trait IdentityProvider {
  async fn load(&self) -> TlsMaterials;                // initial creds
  fn watch(&self) -> Pin<Box<dyn Stream<Item = TlsMaterials> + Send>>; // rotations
}

enum PeerPolicy {
  SpiffeId { expected: String },
  SanAllowlist { dns: Vec<String>, uri: Vec<String>, spki_pins: Vec<String> },
}
```

Built‑in providers:

- SPIFFE (default): Reads X.509 SVID + trust bundle from the SPIRE Workload API UDS, auto‑rotates, and enforces `PeerPolicy::SpiffeId` against the server.
- Files: Reads PEM keypair and CA bundle from disk, watches for changes (inotify/kqueue) and hot‑reconnects; enforces `SanAllowlist` with DNS/URI and optional SPKI pins.
- Vault: Fetches short‑lived certs from Vault PKI (AppRole/JWT/etc.), renews on TTL, and enforces `SanAllowlist`.
- Exec: Runs an external command that prints PEM materials; refreshes on a fixed interval; enforces `SanAllowlist`.

Runtime behavior:

- On start, construct the provider from CLI/config, call `load()` to build `quinn/rustls` client, and connect.
- Subscribe to `watch()`; on update, gracefully reconnect to apply new TLS materials.
- Always enforce peer policy (SPIFFE ID in default mode; SAN allowlist in others).

### 3.4 Token‑based user auth

- **CLI/Web users** authenticate to aw‑serve using **OIDC JWT** (Auth0/Keycloak/…):
  - Bearer token in HTTP `Authorization` for REST/RPC.
  - For HTTP CONNECT, token in `Proxy-Authorization: Bearer …`.
  - For WebSocket, token in `Authorization` header during upgrade.

- **AuthZ**: RBAC mapping `user → allowed executors/projects` and `verbs` (ssh, exec, read‑logs).

### 3.6 Credential scope (executor enrollment only)

All "credentials" in this spec refer to **executor enrollment mTLS identity
materials** used between **aw-agent** and **aw-serve** (SPIFFE X.509 SVIDs or
equivalent PKI certs delivered by the IdentityProvider layer in §3.5). This
work explicitly **does not** touch third-party agent credentials (Codex, Claude
Code, or similar LLM service credentials). Those credentials are tracked in
separate specs and handled by the `crates/ah-agents` stack, which is **out of
scope** for executor enrollment work.

References:

- Enrollment identity spec: [Executor-Enrollment.md §3.5](Executor-Enrollment.md)
- LLM agent credentials: [specs/Public/MVP.status.md](MVP.status.md),
  [specs/Public/3rd-Party-Agents/Codex.md](3rd-Party-Agents/Codex.md),
  [specs/Public/3rd-Party-Agents/Claude-Code.md](3rd-Party-Agents/Claude-Code.md)
- Key source files: `crates/ah-identity-provider/src/lib.rs`,
  `crates/ah-cli/src/agent/enroll.rs`, `crates/ah-connectivity/src/lib.rs`

---

## 4) Transport Layer (Executor ↔ Server)

### 4.1 QUIC session

- The agent dials `quic://<server>:443` using **`quinn`**. The `quinn` endpoint is configured with **`rustls`** tied to SPIFFE‑delivered certs/roots.
- One QUIC connection per executor; **streams** for:
  1. **Control** (hello/heartbeat, resource reports, liveness)
  2. **RPC** (bidirectional request/response, server‑initiated)
  3. **TCP proxy streams** (for SSH and any future port proxy)

### 4.2 Stream contracts

- **Control:**
  - `Hello{ executor_id, version, resources, labels }`
  - Periodic `Heartbeat{ running, load, free_slots }`
  - `Goodbye{ reason }`

- **OpenTcp:**
  - Server → Agent: `OpenTcp{ dst: 127.0.0.1:22, reason: "ssh" }`
  - Agent connects to its local `sshd`, replies `OpenTcpOk{}` or `OpenTcpErr{ code }`, then both sides **pump bytes** until EOF.

- **RPC:** custom framed messages (see §6).

### 4.3 Fallback plan (future)

If UDP/QUIC is blocked, provide an alternate TCP transport (e.g., TLS + HTTP/2 with a stream multiplexer). Same control/RPC semantics over a different carrier.

---

## 5) Edge Ingress on :443 (Client ↔ Server)

### 5.1 HTTP CONNECT tunnel for native SSH

- **Flow:**
  1. Client issues `CONNECT w-123.internal:22` to `https://ap.example.com:443` with `Proxy-Authorization: Bearer <token>`.
  2. aw‑serve authenticates+authorizes, resolves `w-123` → the live QUIC connection.
  3. aw‑serve opens a **QUIC bidirectional stream** to the executor and sends `OpenTcp{127.0.0.1:22}`.
  4. After `200 Connection Established`, aw‑serve **blindly pipes bytes** between client and executor's `sshd`.

- **Client config examples** (no custom binaries required):
  - _OpenBSD `nc`_

    ```
    Host w-*
      HostName %h
      Port 22
      ProxyCommand nc -x ap.example.com:443 -X connect %h %p
      HostKeyAlias %h
    ```

  - _socat_

    ```
    Host w-*
      HostName %h
      Port 22
      ProxyCommand socat - "PROXY:ap.example.com:%h:%p,proxyport=443"
      HostKeyAlias %h
    ```

- **Server implementation:** an `axum`/`hyper` handler for CONNECT that:
  - validates Bearer token and executor ACLs;
  - opens a QUIC stream to the executor;
  - `tokio::io::copy_bidirectional(client_tcp, quic_stream)`.

- **Host keys:** Clients verify the **executors'** `sshd` host key. We set `HostKeyAlias %h` so known_hosts entries are per‑executor (stable).

### 5.2 Browser terminal over WebSocket

- **Why:** Browsers can’t open raw TCP, so we terminate SSH at the server and expose a PTY stream to the browser.
- **Flow:**
  - Browser connects `wss://ap.example.com/ssh/w-123` (JWT in header/cookie).
  - aw‑serve creates an SSH **client session** to the executor (via QUIC `OpenTcp` to local `sshd`), requests a PTY + shell, then bridges WS ⇄ SSH channel.
  - Frontend uses **xterm.js** for display and keyboard handling.

- **Trade‑off:** SSH is **not end‑to‑end** to the executor from the browser (it terminates at aw‑serve). For human convenience this is standard practice.

### 5.3 Browser terminal with WebTransport

- Possible evolution using HTTP/3/WebTransport for better stream control. Still server‑terminated SSH unless we ship a browser‑side SSH implementation (out of scope).

---

## 6) Control Plane & RPC

### 6.1 Framework choice

Use quic-rpc as the primary RPC framework over our existing quinn connection. It maps cleanly to our transport model: one executor maintains a single QUIC connection to the server; each RPC is a separate QUIC stream. This gives us natural isolation and backpressure per call, avoids head‑of‑line blocking, and keeps cancellation semantics simple (drop the stream = cancel the call).

### 6.2 QUIC ↔ RPC mapping

- **Connection:** one QUIC connection per executor (mutually authenticated with SPIFFE SVIDs).
- **Streams:**
  - **Control:** long‑lived unidirectional stream (hello/heartbeat/config).
  - **RPC:** **one bi‑stream per request** created by the server when it invokes a method on an executor (e.g., `LaunchSession`).
  - **Tunnels:** separate bi‑streams for OpenTcp/SSH sessions.
- **Flow control:** QUIC stream‑level flow control provides natural backpressure. If an executor is saturated, new RPC streams will queue at the server until the peer credits more window.
- **Cancellation:** callers drop the stream handle; the callee observes EOF and aborts work if safe.

### 6.3 Service definition pattern

Expose a single `ExecutorControl` service over `quic-rpc`. All payloads derive `Serialize`/`Deserialize` and encode as CBOR by default (JSON available for debugging). Every request carries:

- `request_id` (ULID, optional): lets the scheduler safely retry idempotent calls.
- `trace` block: OpenTelemetry trace/span context propagated end-to-end.
- `authz_context`: entitlements already validated by the server daemon (tenant, project, RBAC role) so the executor can perform fine-grained policy checks locally.

#### LaunchSession (server → executor)

Launch an agent coding session. This is the RPC behind `ah task …` and the REST `POST /api/v1/tasks` flow.

| Field             | Type                      | Source               |
| ----------------- | ------------------------- | -------------------- |
| `session_id`      | ULID                      | ah-serve scheduler   |
| `tenant_id`       | String                    | REST request         |
| `project_id`      | Option<String>            | REST request         |
| `controller_role` | `Leader \| Follower`      | Fleet planner        |
| `submitted_at`    | RFC3339 timestamp         | Scheduler            |
| `spec`            | `SessionSpec` (see below) | Aggregated           |
| `io`              | `IoRouting`               | CLI defaults + flags |
| `deadlines`       | `SessionDeadlines`        | Policy engine        |
| `restart`         | `RestartPolicy`           | Policy engine        |
| `stream_tokens`   | map<`channel`, `token`>   | Event service        |

Notes:

- `session_id`: Stable identifier reused across CLIs, REST, and telemetry.
- `tenant_id`: Optional multi-tenant routing key.
- `project_id`: Enables project-level quota and RBAC.
- `controller_role`: Followers mirror the leader's workspace; leader receives orchestration duties.
- `submitted_at`: For SLA/timeout accounting.
- `spec`: Canonical description of prompt, runtime, workspace, agent, network, and task-scoped secrets.
- `io`: Declares where stdout/stderr/events flow (logs, SSE, websocket, file sinks).
- `deadlines`: Contains hard (`absolute_stop`) and soft (`checkpoint_after`) cut-offs.
- `restart`: Governs auto-retry for transient executor failures.
- `stream_tokens`: Bearer tokens the executor uses to publish timeline/log events back to ah-serve.

`SessionSpec` consolidates everything the task spawner needs in one structure:

Note: `SessionSpec` does **not** include executor enrollment mTLS materials or
third-party agent credentials (Codex/Claude Code).

| Field       | Type                | Description                                                                                                                                                                                                             |
| ----------- | ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `prompt`    | `PromptSpec`        | Final prompt text + attachments as resolved by the CLI (includes rendered templates and merge markers).                                                                                                                 |
| `agent`     | `AgentSpec`         | Agent name/version plus settings schema reference (direct mirror of REST `agent` block).                                                                                                                                |
| `runtime`   | `RuntimeSpec`       | Runtime kind (`devcontainer`, `vm`, `bare`), image/digest, entrypoint, working directory, shell, and runtime-specific options (devcontainer name, Nix profile, Lima VM ID, etc.).                                       |
| `workspace` | `WorkspaceSpec`     | Snapshot identifier, mount path, writable overlay semantics, git metadata, and optional `followerSeeds` for multi-host sync.                                                                                            |
| `resources` | `ResourceRequest`   | CPU (millicores), memory bytes, ephemeral-storage bytes, GPU requirements (count, vendor, min VRAM), and optional network bandwidth floor; matches the REST `runtime.resources` shape and Nomad/Kubernetes conventions. |
| `env`       | map<String, String> | Merged environment variables (user-provided, policy defaults, secrets references). Secrets are wrapped in `SecretRef` to avoid cleartext exposure.                                                                      |
| `mounts`    | `[MountSpec]`       | Additional bind mounts (host → container/session path) with read/write flags.                                                                                                                                           |
| `net`       | `NetworkPolicy`     | Outbound allowlists, SOCKS/CONNECT relay settings, required inbound listeners.                                                                                                                                          |
| `hooks`     | `LifecycleHooks`    | Commands the executor must run before/after launching the agent (provision devcontainer, seed datasets, etc.).                                                                                                          |
| `recording` | `RecordingPolicy`   | Controls terminal/session capture (scope, retention, redaction configuration).                                                                                                                                          |
| `artifacts` | `ArtifactPolicy`    | Directories to persist back to storage and retention rules.                                                                                                                                                             |

Response:

| Field                 | Type                  | Notes                                                                                                             |
| --------------------- | --------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `accepted`            | bool                  | `false` means executor rejected the launch (no resources, policy violation). Scheduler will reschedule elsewhere. |
| `executor_session_id` | Option<String>        | Executor-local handle used in subsequent RPCs/logging.                                                            |
| `error`               | Option<`LaunchError`> | Populated when `accepted=false`; includes machine-readable `code` and human-readable `message`.                   |

#### PauseSession / ResumeSession

Back interactive pause/resume flows (`ah session pause|resume`, REST `/pause` `/resume`). Requests include:

- `session_id`
- `mode` (`checkpoint` vs `suspend`): `checkpoint` tells the executor to flush workspace/cache before pausing; `suspend` only freezes processes.
- `deadline` (optional): guardrail for how long the operation may take.

Responses acknowledge with `{ acknowledged: bool, error?: ControlError }`. Executors emit progress via timeline events so the UI can mirror status transitions.

#### StopSession

Gracefully wrap up (`ah session stop`, REST `/stop`). Request carries `session_id`, `reason`, `deadline`, and a `final_snapshot` directive (take/skip snapshot, artifact policy override). Response mirrors `PauseSession`.

#### CancelSession

Force termination (`ah session cancel`, REST `DELETE /sessions/{id}`). Includes `cancellation_mode` (`SIGTERM`, `SIGKILL`, `reboot`) so policies can escalate if soft termination fails.

#### DispatchProcess

Implements `ah session run <SESSION_ID> …`. Request contains command argv, environment delta, working directory, stdio routing, and execution policy (foreground, background, restart-on-exit). Response returns `pid`, `process_id` (stable handle), and a `log_token` for streaming output via the existing event transport.

This catalog intentionally excludes direct filesystem RPCs. Workspace access happens via the SSH tunnel (`OpenTcp`) for POSIX tooling or through the artifact subsystem. HashiCorp Nomad follows the same pattern—out-of-band HTTP endpoints for file streaming rather than primary RPC methods—so we keep the control surface minimal and auditable.

Mapping summary:

| CLI / REST action                                  | RPC method        |
| -------------------------------------------------- | ----------------- |
| `ah task …` / `POST /api/v1/tasks`                 | `LaunchSession`   |
| `ah session pause` / `POST /sessions/{id}/pause`   | `PauseSession`    |
| `ah session resume` / `POST /sessions/{id}/resume` | `ResumeSession`   |
| `ah session stop` / `POST /sessions/{id}/stop`     | `StopSession`     |
| `ah session cancel` / `DELETE /sessions/{id}`      | `CancelSession`   |
| `ah session run`                                   | `DispatchProcess` |

### 6.4 Namespacing & lanes

Keep **control** traffic on its own stream (or a tiny control service) and invoke **task RPCs** on short‑lived, per‑call streams. If we need priority, we can maintain separate logical “lanes” (e.g., `control`, `task`, `bulk`) by opening them from distinct tasks/services and limiting concurrency per lane at the caller.

### 6.5 Idempotency, retries, and deadlines

- **Idempotency keys:** include `rpc_id` and `task_id` so an executor can de‑duplicate repeats after network loss.
- **Retries:** server may retry non‑started operations; executors should implement at‑least‑once semantics guarded by idempotency.
- **Deadlines:** include optional `deadline_ms` in request metadata; the callee should abort on expiry and close the stream.

### 6.6 Example RPC flow (server → executor)

1. Scheduler selects executor `R` based on the latest heartbeat inventory and opens a `LaunchSession` stream. `R` validates policy, provisions the workspace/runtime, and responds `{ accepted: true, executor_session_id: "session-123" }`.
2. CLI requests `ah session run …` → ah-serve opens `DispatchProcess` on `R` with the session handle. The executor returns `process_id` and starts streaming stdout/stderr back via the log channel referenced in the request.
3. User presses pause in the TUI → ah-serve issues `PauseSession { mode: checkpoint }`. Executor moves the agent into a quiescent state, emits `session.pausing`/`session.paused` timeline events, and acknowledges the RPC.
4. When the SLA window expires, the policy engine sends `StopSession { final_snapshot: { mode: take, label: "auto" } }`. Executor flushes artifacts, captures the snapshot, and acknowledges.
5. If the executor becomes unhealthy before the stop completes, ah-serve escalates with `CancelSession { cancellation_mode: SIGKILL }` and records the failure for rescheduling.

### 6.7 Scheduling hook

- Executor `Hello` includes rich static metadata:
  - `executor_id`, semantic version of ah-agent, build hash.
  - Host facts: OS name/version/build, kernel, architecture, virtualization hints, region/zone, tags/labels, supported runtimes, and SSH endpoint fingerprint.
  - `ResourceCapacity` block summarizing total allocatable resources: logical CPU cores (and clock info), memory bytes, ephemeral storage, dedicated NVMe, GPU inventory (vendor, model, driver version, VRAM), and network characteristics (max egress throughput, latency tier). Align capacities with Kubernetes `capacity/allocatable` semantics so the scheduler can reason about overcommit in a familiar way.

- Periodic `Heartbeat` (default every 5 seconds) reports dynamic state:
  - `timestamp` and monotonic `uptime_ms`.
  - `ResourceUsage`: 1-minute CPU load average per core, memory used/free (RSS + cache breakdown), ephemeral disk usage, GPU utilization per device (core % + memory %), and current network throughput. Nomad clients expose similar deltas; we mirror that model so scheduling heuristics like bin packing behave predictably.
  - `Sessions`: list of active `executor_session_id`, their states (`running`, `pausing`, `stopped`), and cumulative resource reservations.
  - `HealthChecks`: results of executor-local probes (SSH loopback, workspace mount availability, container runtime health). Each probe records `name`, `status`, `latency_ms`, and optional `details`.
  - `alerts`: optional array of warning strings for transient conditions (disk pressure, GPU ECC errors, etc.).

- Server consumes the heartbeat stream to keep its resource graph current, then invokes `LaunchSession` when placing new work.

### 6.8 Capability advertisement

`ResourceCapacity` answers _how much_ an executor can do; the
**capability set** answers _what kinds_ of work it can do. The
scheduler needs both: a session requiring `browser.automation@v1` must
not land on a headless server even if it has spare CPU.

#### `FeatureDescriptor`

```rust
pub struct FeatureDescriptor {
    /// Namespaced canonical name, e.g. "browser.automation".
    pub name: FeatureName,
    /// Semver of the capability surface (separate from ah-agent version).
    pub version: String,
    /// Optional attribute bag with kind-specific facts.
    pub attributes: BTreeMap<String, serde_json::Value>,
    /// Scope of usability.
    pub scope: FeatureScope,
    /// Current health.
    pub health: FeatureHealth,
}

pub enum FeatureScope {
    /// Usable by any session on this executor.
    SystemWide,
    /// Capped — N concurrent sessions can use it (e.g. one Wayland
    /// compositor per nested session, N pre-provisioned login accounts).
    PerSessionAccount { max_concurrent: u16 },
    /// Single-instance lock (e.g. one X server, one phone-tethered iMessage).
    Singleton,
}

pub enum FeatureHealth {
    Available,
    Degraded { reason: String },
    Unavailable { reason: String },
}
```

`FeatureName` is a canonical, namespaced string. Names live in
`ah_domain_types::executor_features::CANONICAL` and follow
`<group>.<name>` form (no version suffix in the name — the version
field carries that).

#### Canonical feature catalog (v1)

The catalog below is the initial canonical set. New canonical names
are added via a one-paragraph RFC in `specs/Public/Executor-Features-RFCs/`
that registers the name, version, and attribute schema. Executors may
also advertise non-canonical names (see § Executor-side manifest); the
scheduler accepts them but the WebUI shows a "non-canonical" tag.

| Group       | Name                   | Attributes                                                                                                                                  | Notes                                                                            |
| ----------- | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| `browser`   | `automation`           | `engines: [chromium\|firefox\|webkit]`, `headed: bool`, `cdp_screencast: bool`, `vnc: bool`                                                 | Backed by `ah browser`.                                                          |
| `desktop`   | `automation`           | `os: linux-wayland\|linux-x11\|macos\|windows`, `accessibility_backend: at-spi\|ui_automation\|nsaccessibility`, `appium_version: <semver>` | Backed by `ah desktop`.                                                          |
| `desktop`   | `rustdesk`             | `version: <semver>`                                                                                                                         | RustDesk available for remote interactive viewport.                              |
| `desktop`   | `vnc`                  | —                                                                                                                                           | Generic VNC server reachable.                                                    |
| `vm`        | `kvm`                  | `kernel_min: <semver>`, `nested_virt: bool`                                                                                                 | Linux VM via KVM/Lima/Colima.                                                    |
| `vm`        | `apple_virtualization` | `arch: arm64\|x86_64`                                                                                                                       | macOS Virtualization.framework.                                                  |
| `vm`        | `hyperv`               | —                                                                                                                                           | Windows.                                                                         |
| `vm`        | `wsl2`                 | `distro: <name>`                                                                                                                            | Windows Subsystem for Linux 2.                                                   |
| `container` | `docker`               | `version: <semver>`                                                                                                                         | —                                                                                |
| `container` | `podman`               | `version: <semver>`                                                                                                                         | —                                                                                |
| `container` | `gvisor`               | —                                                                                                                                           | runtime sandbox available.                                                       |
| `gpu`       | `cuda`                 | `version: <semver>`, `devices: [{vendor, model, vram_bytes}]`                                                                               | Mirrors `ResourceCapacity.gpu` but as a capability gate.                         |
| `gpu`       | `rocm`                 | `version: <semver>`                                                                                                                         | AMD.                                                                             |
| `gpu`       | `metal`                | `version: <semver>`                                                                                                                         | macOS Metal.                                                                     |
| `messaging` | `imessage`             | `apple_id_account: <opaque-id>`                                                                                                             | macOS executor with Messages.app + accessibility permission granted to AH agent. |
| `messaging` | `signal_desktop`       | `version: <semver>`                                                                                                                         | Signal Desktop installed and logged in.                                          |
| `messaging` | `kakaotalk_desktop`    | `version: <semver>`                                                                                                                         | —                                                                                |
| `messaging` | `wechat_desktop`       | `version: <semver>`                                                                                                                         | —                                                                                |
| `network`   | `egress_public`        | `tier: low\|medium\|high`                                                                                                                   | Some executors are LAN-only and cannot reach the public internet.                |
| `network`   | `port_forward`         | —                                                                                                                                           | Can publish a port reachable by clients via the access-point.                    |
| `crypto`    | `tpm2`                 | —                                                                                                                                           | TPM2 sealing available.                                                          |
| `crypto`    | `secure_enclave`       | `vendor: apple\|amd-sev\|intel-tdx`                                                                                                         | —                                                                                |
| `os`        | `*`                    | `family, version, kernel`                                                                                                                   | Always emitted (one per executor).                                               |

Feature names are stable; attributes may extend by appending new
optional keys. A new required attribute requires a major-version bump
on the feature (e.g. `browser.automation@v2`).

#### `Hello` extension

```rust
pub struct Hello {
    // ...existing fields (executor_id, version, host_facts, ResourceCapacity)...
    pub features: Vec<FeatureDescriptor>,
    pub feature_set_hash: u64, // FxHash of the canonicalized features list
}
```

The hash is computed over a canonical encoding (features sorted by
name, attributes sorted by key, scope serialized in a deterministic
form). The server stores both the full list and the hash.

#### `Heartbeat` extension

```rust
pub struct Heartbeat {
    // ...existing fields...
    pub feature_set_hash: u64, // current hash
}
```

If the heartbeat's hash diverges from the server's stored hash, the
server immediately issues `FeaturesReannounce` (a server→executor RPC
declared on `ExecutorControl`) and the executor replies with the full
fresh `Vec<FeatureDescriptor>`. This minimizes per-heartbeat payload
while preserving correctness on feature changes (driver install,
RustDesk service crash, account login).

#### Feature health updates

Individual feature health can change without the feature set changing.
Executors include a small `feature_health_diff` field on the heartbeat:

```rust
pub struct FeatureHealthDiff {
    pub changes: Vec<(FeatureName, FeatureHealth)>,
}
```

The server applies the diff in place and updates the hash deterministically.

#### Executor-side manifest

A YAML file at `/etc/agent-harbor/executor-features.yaml` (Linux/macOS)
or `%ProgramData%\AgentHarbor\executor-features.yaml` (Windows) merges
with probe-discovered features. The merge order is:

1. Built-in probe library detects features (chromium binary, RustDesk
   socket, KVM `/dev/kvm`, etc.).
2. Manifest overrides for the canonical catalog (e.g. force-disable a
   feature the probe found, or add an attribute).
3. Manifest registers non-canonical features (custom internal tools).

```yaml
# Example executor-features.yaml
features:
  - name: browser.automation
    version: '1.0'
    attributes:
      engines: [chromium]
      headed: true
      cdp_screencast: true
    scope: SystemWide
    health: Available

  - name: messaging.imessage
    version: '1.0'
    attributes:
      apple_id_account: 'ops-bot-mac-mini-3'
    scope: { PerSessionAccount: { max_concurrent: 1 } }
    health: Available

  # Non-canonical: organization-specific tool
  - name: example.internal_doc_signer
    version: '1.0'
    attributes:
      ca: 'internal-pki-root'
    scope: SystemWide
    health: Available

overrides:
  # Force-disable a probe-discovered feature
  - name: vm.kvm
    health:
      Unavailable: { reason: 'host policy disables nested virt' }
```

The manifest is hot-reloaded; on change, the executor recomputes the
feature set, emits a new hash on the next heartbeat, and the server
issues `FeaturesReannounce`.

#### Placement matching

`LaunchSession.spec` gains a `required_features` field:

```rust
pub struct SessionSpec {
    // ...existing fields...
    pub required_features: Vec<RequiredFeature>,
}

pub struct RequiredFeature {
    pub name: FeatureName,
    pub version_req: VersionReq, // semver requirement
    pub attribute_constraints: Vec<AttributeConstraint>,
    pub scope_required: Option<FeatureScope>,
}

pub enum AttributeConstraint {
    Equals { key: String, value: serde_json::Value },
    OneOf { key: String, values: Vec<serde_json::Value> },
    Contains { key: String, value: serde_json::Value }, // array contains value
}
```

The scheduler's placement function evaluates candidates as follows:

```
for executor in healthy_executors:
    for required in spec.required_features:
        match executor.features find by required.name:
          case Some(f):
            if !required.version_req.matches(f.version): reject
            if f.health != Available: reject (unless degraded acceptable)
            for c in required.attribute_constraints:
                if !c.matches(f.attributes): reject
            if let Some(scope) = required.scope_required:
                if !scope_compatible(f.scope, executor.session_count(name)):
                    reject
          case None: reject
    if not rejected: emit candidate (executor, score)

# Score combines resource fit + feature locality + executor load.
pick top candidate, fall back to next on RPC failure.
```

When no executor matches, the scheduler returns a structured error
(`NoMatchingExecutor { unmet: Vec<UnmetFeatureReason> }`) that the
caller surfaces:

> No executor in this tenant advertises `messaging.imessage@>=1.0`.
> Provision a macOS executor with Messages.app and accessibility
> permissions, or remove `required_features` from the AMPA install.

#### REST endpoints

```
GET    /api/v1/executors                                   ?features=<name>&healthy=true
GET    /api/v1/executors/{id}                              — includes features
GET    /api/v1/executors/{id}/features
GET    /api/v1/executor-features/catalog                    — canonical names
GET    /api/v1/executor-features/by-name/{name}             — which executors advertise
POST   /api/v1/executors/{id}/features/reannounce           — admin RPC trigger
```

Authorization: tenant admins see executors in their tenant; the
catalog is global.

#### Manager-agent tool

The manager agent gets a tool surface:

- `executor_inventory(filter)` — returns executors and their features.
- `executor_feature_lookup(name)` — returns executors advertising a
  feature.
- `executor_placement_dryrun(required_features)` — returns the
  matching set without launching a session.

These tools are read-only and tenant-scoped; the manager agent uses
them to answer "do we have somewhere we can run an iMessage adapter?"
and to author error messages when a delegated agent's configuration is
unsatisfiable.

#### Feature-set storage

```sql
CREATE TABLE executor_features (
    executor_id     TEXT NOT NULL,
    feature_name    TEXT NOT NULL,
    feature_version TEXT NOT NULL,
    attributes      BLOB NOT NULL,           -- canonical JSON
    scope           TEXT NOT NULL,
    health          TEXT NOT NULL,
    health_detail   TEXT,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (executor_id, feature_name)
);
CREATE INDEX executor_features_name ON executor_features (feature_name, health);
```

The scheduler reads this table for placement; it is refreshed by the
`Hello` and `FeaturesReannounce` handlers.

#### Verification points

1. An executor's `Hello` carries `features` and `feature_set_hash`;
   the server persists both.
2. Changing `executor-features.yaml` causes the next heartbeat hash
   to diverge; the server issues `FeaturesReannounce` and the executor
   replies with the fresh list.
3. A `FeatureHealthDiff` on heartbeat updates individual feature
   health without forcing a full re-announce.
4. A `LaunchSession` with `required_features = [browser.automation@>=1.0]`
   is placed on an executor that advertises it and rejected from one
   that does not.
5. A `required_features` constraint that no executor satisfies returns
   `NoMatchingExecutor` with a structured `unmet` reason that names
   the missing feature and version range.
6. `PerSessionAccount { max_concurrent: N }` features bind only N
   concurrent sessions; the (N+1)th placement attempt fails over to
   another executor.
7. Non-canonical features advertised by an executor are accepted,
   stored, and selectable in placement constraints; the REST surface
   tags them.

---

## 7) Security model

- **mTLS** between aw‑agent and aw‑serve via SPIFFE SVIDs and trust bundles.
- **Least‑privilege OpenTcp:** Agent only accepts **allow‑listed destinations** (default: `127.0.0.1:22`).
- **Per‑request AuthZ:** aw‑serve enforces `user → executor → verb` for CONNECT, WebSocket, and RPC.
- **Key management:**
  - Executors use OS `sshd` host keys as usual (rotate per your policy).
  - aw‑serve’s SSH client for web terminal uses short‑lived ephemeral keys or a managed keyring.

- **Audit:** Server logs who opened which tunnel to which executor (and why). (Details to be filled in phase 2.)

---

## 8) Concrete tech choices (Rust & Web)

**Runner↔Server (transport):**

- `quinn` (QUIC) for multiplexed, reliable streams over UDP/443.
- `rustls` for TLS; certs/roots sourced from SPIFFE Workload API via the `spiffe` crate.

**Edge HTTP server:**

- `axum` (on `hyper`) for HTTPS endpoints, including a custom **CONNECT** handler and **WebSocket** upgrades.

**SSH pieces:**

- **Native clients:** no special client lib required; they use HTTP CONNECT.
- **Server‑side SSH (for browser):** `russh` client to the executor; pty channel bridged to WebSocket.
- **Terminal in browser:** `xterm.js`.

**Message formats:** prost (Protobuf) or serde+CBOR for control/RPC; small and explicit.

---

## 9) NixOS modules (SPIFFE + services)

The following sketches show how we’ll model this declaratively. (Names are illustrative.)

### 9.1 Server host

```nix
{ config, pkgs, lib, ... }:
let
  domain = "ap.example.com";
in {
  services.spire-server.enable = true;            # or run spire-server elsewhere
  services.spire-agent.enable = true;             # so ah-serve can fetch its SVID

  # Expose the Workload API socket to ah-serve
  systemd.services.ah-serve = {
    wantedBy = [ "multi-user.target" ];
    after    = [ "network-online.target" "spire-agent.service" ];
    serviceConfig = {
      Environment = [
        "SPIFFE_ENDPOINT_SOCKET=/run/spire/sockets/agent.sock"
        "AH_LISTEN_ADDR=0.0.0.0:443"
      ];
      ExecStart = "${pkgs.ah}/bin/ah server";    # our binary
      DynamicUser = true;
      AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
    };
  };
}
```

### 9.2 Executor hosts

```nix
{ config, pkgs, lib, ... }:
{
  services.openssh.enable = true;                 # executor's sshd (on 127.0.0.1:22 allowed)
  services.spire-agent.enable = true;             # fetch SVID for ah-agent

  systemd.services.ah-agent = {
    wantedBy = [ "multi-user.target" ];
    after    = [ "network-online.target" "spire-agent.service" "sshd.service" ];
    serviceConfig = {
      Environment = [
        "SPIFFE_ENDPOINT_SOCKET=/run/spire/sockets/agent.sock"
        "AH_REMOTE_SERVER=https://ap.example.com"  # used by enroll
      ];
      ExecStart = "${pkgs.ah}/bin/ah executor enroll --remote-server ${config.environment.variables.AH_REMOTE_SERVER} --identity spiffe --spiffe-socket /run/spire/sockets/agent.sock --expected-server-id spiffe://example.org/ah/serve";
      DynamicUser = true;
    };
  };
}
```

> In SPIRE, define registration entries so that processes matching `ah-agent` and `ah-serve` receive the intended SPIFFE IDs. Choose appropriate node/workload attestors (e.g., `x509pop`, cloud IID, k8s) for your environment.

---

## 10) Protocol sketches

### 10.1 Control

```text
stream: CONTROL (uni)
Client (agent) → Server
  Hello{executor_id, version, resources, labels}
  ⟲ Heartbeat{running, load, free_slots}
Server → Client
  Ack{now, config_hash}
```

### 10.2 OpenTcp (SSH)

```text
stream: TUNNEL (bi)
Server → Agent: OpenTcp{dst = 127.0.0.1:22}
Agent  → Server: OpenTcpOk{}
Then: raw TCP byte‑pump until EOF.
```

### 10.3 RPC (example)

```protobuf
service ExecutorControl {
  rpc LaunchSession(LaunchSessionRequest) returns (LaunchSessionResponse);
  rpc PauseSession(PauseSessionRequest)   returns (ControlAck);
  rpc ResumeSession(ResumeSessionRequest) returns (ControlAck);
  rpc StopSession(StopSessionRequest)     returns (ControlAck);
  rpc CancelSession(CancelSessionRequest) returns (ControlAck);
  rpc DispatchProcess(DispatchProcessRequest) returns (DispatchProcessResponse);
}
```

(Tied to a QUIC bi‑stream; either `tarpc` custom transport or length‑prefixed protobuf frames.)

---

## 11) Client ergonomics

### 11.1 SSH via CONNECT (no custom binaries)

`~/.ssh/config`:

```sshconfig
Host w-*
  HostName %h
  Port 22
  ProxyCommand nc -x ap.example.com:443 -X connect %h %p
  HostKeyAlias %h
```

Usage: `ssh ubuntu@w-123`.

### 11.2 Browser terminal

- Open `https://ap.example.com/ui/ssh/w-123` → JWT auth → xterm.js connects to `wss://…/ssh/w-123`.

### 11.3 Task submission

- `ah task run --remote-server https://ap.example.com --executor w-123 ./job.yaml`

---

## 12) Edge cases & notes

- **Client IP visibility on executor:** executor's `sshd` sees `127.0.0.1` because the agent dials localhost. Log real client IP at the server.
- **Rate limiting & DoS:** apply per‑user/rate policies at CONNECT/WebSocket handlers.
- **Large file copy over RPC:** prefer SSH `scp`/`sftp` through the tunnel, or dedicated artifact storage.
- **Firewalling on executors:** `sshd` can be bound to `127.0.0.1` only; agent is the only path in.

---

## 13) Milestones

1. Minimal: agent QUIC connect; hello/heartbeat; CONNECT handler; SSH tunnel.
2. RPC v0: `LaunchSession`/`StopSession`; placement by label.
3. Web terminal (russh client + xterm.js).
4. Policy engine & hardened allow‑lists; production SPIRE rollout.

---

## 14) Appendix: Crates & libs we’ll use

- **QUIC:** `quinn`
- **TLS:** `rustls`
- **SPIFFE Workload API (Rust):** `spiffe` crate for fetching SVIDs/bundles.
- **HTTP/HTTPS server:** `axum` on `hyper`
- **WebSocket:** `axum::extract::ws` (or `axum-tungstenite`)
- **SSH (server‑side client for web):** `russh`
- **Framing/IDL:** `prost` (Protobuf) or `serde`+`cbor`
- **Async runtime:** `tokio`

That’s the blueprint. Next step: pick the framing (tarpc vs protobuf), then stub the QUIC control loop and a CONNECT handler, and wire a trivial `LaunchSession` RPC.
