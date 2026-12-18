<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Managed Agent Sandbox Executor — observing third-party-controlled agent runs
status: Draft, Needs-Implementation
last_updated: 2026-06-10

---

# Managed Agent Sandbox Executor

## Implementation Status

- Status: Planned / In Discovery (`☐`)
- Experimental CLI flag: `✓` (`--experimental-features managed-sandbox`)
- Managed sandbox executor implementation: `☐` (Discovery PoC pending)

---

## Summary

Adds a **third executor class** to the model spelled out in
[REST-Service/API.md §"The enrollment channel"](REST-Service/API.md#the-enrollment-channel-server--executor):

- **Class 1 — Local executor**: an `ah` daemon on the user's
  workstation spawns a local Tart/Lima/QEMU VM. AH controls the
  provisioning step and the credential bootstrap.
- **Class 2 — Cloud-VM executor**: an `ah` daemon or central
  `ah serve` deployment provisions a cloud VM via a Cloud-VM-Adapter.
  AH controls the provisioning step and the credential bootstrap
  ([Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md)).
- **Class 3 — Managed agent sandbox** _(this document)_: a
  third-party provider (Codex Cloud / OpenAI ChatGPT Codex, Google
  Antigravity Remote Agents, GitHub Coding Agent, Claude.ai Code's hosted sandbox,
  Cursor's hosted agents, etc.) owns the VM, owns its lifecycle,
  and runs an agent process inside it. **AH does not provision the
  VM and cannot inject credentials at boot.** The user can only
  configure a _persistent cached environment_ — a setup script that
  runs once when the sandbox is created and whose result the
  provider caches across task runs.

This class is the most observability-constrained of the three. It
exists so AH-recorded timelines, AHR streaming, and the
session-diff/files endpoints still work for users whose agent runs
happen in these managed environments, with explicit caveats about
what _can't_ be recorded.

## 1. Scope and non-goals

In scope:

- The persistent-environment setup snippet AH-aware users add to
  their Codex Cloud / Antigravity / GitHub-Coding-Agent / Claude.ai-Code
  configuration (one-time per sandbox, cached).
- The `ah agent inject-into-parent` command the agent itself invokes
  on every task to start instrumentation.
- The pre-shared attach-token identity model (replaces the
  per-VM bootstrap-token model from
  [Cloud-VM-Bootstrap-Wire.md §2](Cloud-VM-Bootstrap-Wire.md#2-canonical-bootstrap-payload)).
- The `POST /api/v1/executors/sandbox-attach` server endpoint and
  its rate-limit + revocation semantics.
- The MITM proxy that captures LLM API traffic and forwards
  recordings into the standard AHR pipeline.
- The recording-coverage limitations and how to surface them to
  users so they don't mistake "no AHR data" for "agent did
  nothing".

Out of scope:

- Bypassing the third-party provider's TOS. AH instructs the
  agent to instrument itself only after the user opts in by
  configuring the sandbox and including the AH preamble in their
  task prompt. Providers that prohibit on-host instrumentation
  cannot be supported under this class.
- Reproducible builds inside the sandbox. The provider controls
  the image; AH inherits whatever the sandbox state happens to be.
- Per-session credential bootstrap (no LLM-token mounts, no
  per-task secret delivery — the sandbox already has the user's
  provider-issued credentials and AH does not handle them).

## 2. Threat & trust model (how this differs from Class 2)

For an enrolled executor (Class 2), every VM has a per-instance
SPIFFE SVID rotated by SPIRE, and credentials are bootstrapped
once at first boot with a single-use JWT. None of that applies here:

| Property                               | Class 2 (Cloud VM)               | Class 3 (Managed Sandbox)                                                                                                                                                                                                                            |
| -------------------------------------- | -------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| AH controls VM provisioning            | yes                              | **no — provider does**                                                                                                                                                                                                                               |
| Identity rotates per VM                | yes (per-boot SVID)              | **no — pre-shared, user-scoped**                                                                                                                                                                                                                     |
| Credential lives only in-VM            | yes (in-memory after enrollment) | **also in user's provider config**                                                                                                                                                                                                                   |
| AH starts the agent process            | yes (`LaunchSession` RPC)        | **no — provider starts it**                                                                                                                                                                                                                          |
| AH can record session start            | yes (RPC moment)                 | **no — only from preamble onward**                                                                                                                                                                                                                   |
| Agent compliance required              | no                               | **yes — agent must execute the preamble**                                                                                                                                                                                                            |
| Revocation latency                     | one SVID rotation (≤ 1 h)        | **immediate on `DELETE`: future attach rejected at once; active sessions flagged `terminating` and live transport torn down (sub-second, fail-closed); rotation is only a cached-snippet recovery mechanism, not the revocation latency** (see §5.2) |
| Per-user token compromise blast radius | one VM                           | **all sandboxes for that user across all providers using the same token**                                                                                                                                                                            |

The class's identity is a **long-lived, per-user bearer token**
("attach token") that:

- Is minted by `ah serve` and bound to a single user account.
- Is presented at every `sandbox-attach` call to authenticate the
  sandbox as belonging to that user.
- Can be scoped further by the user to specific
  (provider, project) pairs at mint time.
- Is rotatable; revoking it invalidates all future attach calls
  from that user's sandboxes without requiring a re-config of the
  sandbox itself if the user uses the rotation-aware setup
  snippet (§5).
- Lives in the user's sandbox environment file
  (`~/.config/agent-harbor/managed-sandbox.toml`) at mode `0600`.

The compromise model: an attacker with the attach token can post
_fake_ AHR records to the server for sessions claiming to be the
user's. They cannot read prior recordings (different scope), they
cannot launch tasks (different scope), and the server SHOULD mark
attached sessions whose attach-token issuance is "unfamiliar"
(new sandbox host, large geographic jump, anomalous setup
fingerprint) for human review. **When the user revokes the token,
revocation is immediate — not "effective next rotation":** the
`DELETE` endpoint (§5.2) rejects future attach at once **and**
proactively tears down the token's active sessions' live transport,
so a stolen token's in-flight session cannot run to completion. The
"Revocation latency" row above and §5.2 are the same model; rotation
(§5.2 `/rotate`) is only a cached-snippet recovery convenience, never
the revocation mechanism.

**MITM CA keys are sandbox-local, never central.** The interpose proxy terminates TLS with a
CA the agent's clients trust, so it must control a CA private key.
That CA MUST be **generated fresh and unique inside each sandbox**
during Stage A (`ah managed-sandbox install-ca --generate-local`);
its private key never leaves the sandbox. The AH server MUST NOT
issue, hold, escrow, or distribute a MITM CA private key: a single
shared CA installed across untrusted, provider-owned sandboxes would
let any user extract the key and MITM the HTTPS traffic of every
other user who trusts it — a catastrophic PKI failure. This matches
`LLM-API-Proxy-MITM.status.md`, whose proxy likewise uses a
locally-generated CA. Because the CA is per-sandbox, its trust is
confined to that sandbox's own trust store and never anchors trust
for any other environment.

**CA install MUST NOT require root — per-process trust is the default,
system trust is opt-in.** `install-ca --trust-store system` writes to
the OS trust store, which **fails on unprivileged CI runners and rootless
containers** (no write access to `/etc/ssl`, `/usr/local/share/ca-certificates`,
the macOS System keychain, or the Windows root store) and contradicts the
"prefer per-process trust over a global store" principle. Therefore the
**default `--trust-store user`** installs the fresh CA to a **user-writable
path** (`~/.config/agent-harbor/ca.pem`) and makes the agent's clients trust
it **per-process**, by exporting the standard CA-bundle env vars into the
agent process tree (matching
[LLM-Request-Capture.md § trust injection](LLM-Request-Capture.md)):
`NODE_EXTRA_CA_CERTS` (Node.js), `SSL_CERT_FILE` + `CURL_CA_BUNDLE`
(Go/Rust/curl/OpenSSL), and `REQUESTS_CA_BUNDLE` (Python). This needs **no
elevated privileges** and confines trust to exactly the processes that must
MITM their own LLM traffic. `--trust-store system` remains available for
sandboxes that genuinely provide (and want) global trust with the required
privilege, but it is **never** required for a managed-sandbox attach; a
conformance test runs `install-ca` as an **unprivileged user** and asserts a
brokered LLM request succeeds with per-process trust and no root.

## 3. Lifecycle

```
                                ┌──────────────────────────┐
                                │  AH server (ah serve)    │
                                └──────────────────────────┘
                                        ▲
                                        │ POST /executors/sandbox-attach
                                        │ Authorization: Bearer <attach_token>
                                        │ request carries sandbox_ca_cert_pem (audit only)
                                        │ → { session_id, ahr_stream_url, per_task_token }
                                        │
┌─────────────────────────────────────────────────────────────────────────┐
│ Managed sandbox (Codex / Antigravity / GitHub Coding Agent / Claude.ai) │
│                                                                         │
│  ┌──────────────────────────────┐                                       │
│  │  Persistent cached env       │   one-time setup-script artifacts:    │
│  │  - ah CLI                    │   - /usr/local/bin/ah                 │
│  │  - AH CA cert in trust store │   - /etc/ssl/certs/ah-mitm-ca.pem     │
│  │  - managed-sandbox.toml      │   - ~/.config/agent-harbor/...        │
│  └──────────────────────────────┘                                       │
│                                                                         │
│  Per-task run starts here ↓                                             │
│  ┌──────────────────────────────┐                                       │
│  │  Provider's agent process    │                                       │
│  │  (codex CLI / agy / claude   │                                       │
│  │   coding agent / cursor)     │                                       │
│  │                              │                                       │
│  │  Receives task prompt with   │                                       │
│  │  AH preamble baked in.       │                                       │
│  │                              │                                       │
│  │  Executes:                   │                                       │
│  │    ah agent inject-into-parent     │ ─── (§4) hot-attach interpose +       │
│  │      --task $AH_TASK_ID      │      MITM proxy + AHR streaming       │
│  │                              │                                       │
│  │  (subsequent agent           │                                       │
│  │   commands flow through the  │                                       │
│  │   interpose layer)           │                                       │
│  └──────────────────────────────┘                                       │
└─────────────────────────────────────────────────────────────────────────┘
```

The three stages:

**Stage A — Sandbox configuration** _(one-time per sandbox, cached by
provider)_. User pastes the AH-supplied setup snippet into the
provider's "environment setup" / "Dev environment" /
"customizations" UI. Snippet:

1. Downloads the `ah` CLI binary for the sandbox's platform and
   architecture (from a release URL pinned by content hash).
2. Writes `~/.config/agent-harbor/managed-sandbox.toml` with
   `server_url`, `server_tls_pin_sha256`, `attach_token`. The
   attach token is what the user copied from the AH WebUI's
   "Managed Sandbox" page.
3. **Generates a fresh, unique MITM CA keypair locally inside the
   sandbox** and installs _that_ cert into the system trust store,
   so the agent's HTTPS clients accept the proxy's intercept cert
   at runtime. The CA private key never leaves this sandbox, and
   the AH server never issues, holds, or distributes it (see the
   security note below) — a shared central CA private key would let
   any user extract it and MITM every other user who trusts that CA.
4. Pre-warms the QUIC route by opening a single attach probe
   (`ah managed-sandbox probe`) — early failure on stage A is far
   easier to debug than failure inside an agent run.

The provider caches the result of Stage A; subsequent task
invocations start from the cached state, so Stage A's cost is
amortized.

**Stage B — Per-task injection** _(every task run; one
`inject-into-parent` invocation)_. The user's task prompt starts
with the AH preamble (template-supplied or user-pasted):

> **AH instrumentation required.** Before doing any other work, run the
> §6.5 preamble (capture-check-`source`, **not** `eval "$(…)"`, which
> would discard the command's exit status). If the command exits
> non-zero, STOP and report `"AH attach failed: <stderr>"` instead of
> attempting the task.

The agent obeys, `ah agent inject-into-parent`:

1. Reads `~/.config/agent-harbor/managed-sandbox.toml`.
2. Locates the real agent process. It does **not** blindly trust
   `getppid()`: if the agent invoked the command through an
   intermediate launcher (`sh -c "…"`, a language `os.system()`
   wrapper, etc.), `getppid()` is the short-lived subshell, which
   exits right after — leaving the interpose layer attached to a
   dead process and the agent running un-instrumented. Instead it
   **walks up the process tree** (`/proc/<pid>/stat` → `ppid`),
   skipping known transient launchers (`sh`, `bash`, `dash`,
   `env`, `cmd.exe` running `-c`), to find the persistent agent
   process, and attaches the interpose layer to that process's
   **process group** (`setpgid`/`getpgrp`) so the agent and all its
   future children are covered even if the immediate parent exits.
3. Posts `POST /api/v1/executors/sandbox-attach` with the
   attach token, the task id, the parent process's argv0,
   the sandbox's host fingerprint, and a fresh per-task ephemeral
   public key. Server returns `{ session_id, ahr_stream_url,
per_task_token }`. The per-task token scopes the rest of the
   session's AHR posts to this one task.
4. Starts an in-process MITM proxy on `127.0.0.1:<random>` whose
   leaf cert chains to the CA installed in Stage A.
5. Hot-attaches the interpose layer to the parent agent process
   per §4's mechanism (with the fallback chain spelled out
   there); the layer sets `HTTPS_PROXY` for the agent's children
   and starts forwarding command-trace + LLM-API records to the
   AHR stream over QUIC (or HTTPS-over-TCP fallback if the
   sandbox blocks UDP-443).
6. Runs the **coverage canary** (§4.4): drives a sentinel shell
   command and a sentinel HTTPS request and confirms both surface in
   the AHR stream. Only on a passing canary does it exit 0 _while
   leaving the interpose layer running in the parent_; a failed
   canary exits non-zero (`coverage_canary_failed`) so the preamble
   STOPs the run instead of proceeding un-recorded. The agent resumes
   its task; recording is live from this moment forward.

**Stage C — Per-task teardown** _(automatic on agent exit)_.
The interpose layer's atexit handler flushes the AHR buffer,
sends `recording/finalize`, and disconnects. If the agent process
SIGKILLs without unwinding, the server detects the dead AHR stream
within ~30 s and marks the session `ended_unexpectedly`.

## 4. `ah agent inject-into-parent`

> **Provisional command** (per
> [CLI.md §"ah agent inject-into-parent — Provisional"](CLI.md#ah-agent-inject-into-parent--provisional)).
> Gated behind the global flag
> `--experimental-features managed-sandbox`. The gate is removed
> only after at least one per-provider PoC succeeds (see §10).

```
ah agent inject-into-parent --task <task-id>
                      [--no-mitm-proxy]
                      [--llm-api-only]
                      [--config <path>]
                      [--quiet | --verbose]
```

**Effect**: attaches AH's command-trace + LLM-MITM-proxy
instrumentation to the **persistent agent process** (found by
walking the process tree, not by trusting `getppid()` — see §Stage
B step 2) and its process group, and arranges for that
instrumentation to outlive `inject-into-parent`'s own exit. The
command itself is oneshot and short-lived (the persistent state
lives in the attached agent, not in this CLI).

**Why "into parent" and not "into self":** the agent's CLI is what
the provider already started; AH needs to instrument _that_, not
spawn a new process tree. The agent invokes `inject-into-parent`
as one of its shell commands, so the agent is (transitively) the
ancestor — but because it may be reached through a subshell, the
CLI resolves the true agent by walking up past transient
launchers rather than assuming it is exactly `getppid()`.

### 4.1 Injection mechanism (with portability fallback chain)

Different managed sandboxes grant very different capabilities.
`inject-into-parent` tries the strongest available mechanism and
falls back. Implementation order:

1. **`ptrace`-based syscall interpose** (Linux only; requires
   `CAP_SYS_PTRACE` or `kernel.yama.ptrace_scope=0`). Strongest:
   sees every syscall the agent makes, can capture command exec,
   file writes, network connects. Used when available.
2. **`LD_PRELOAD` via shell-evaluated exports** (Linux): a child
   process **cannot** write its parent's environment — the Linux
   kernel exposes `/proc/<pid>/environ` as **read-only** (no
   `.write` handler; a write fails `-EACCES`/`-EIO`), so the parent
   env can only be changed by the parent evaluating new exports
   **itself**. Accordingly, when `ptrace` is unavailable
   `inject-into-parent` **prints `export …` lines to stdout** and
   the preamble **captures them to a file, checks the command's exit
   status, and only then `source`s the file** in the agent's own shell
   (the §6.5 form — never `eval "$(…)"`, which discards the command's
   exit status), so the agent's own shell applies
   `LD_PRELOAD=ah-shim.so` (and the `PATH` shim below) to itself for
   all subsequent commands. This catches child commands the agent
   spawns; it still cannot instrument work the already-running agent
   does purely in-process.
3. **PATH-wrap interpose** (universal POSIX fallback): the same
   capture-check-`source` mechanism prepends a `~/.ah/shims/` directory to
   `PATH` in the agent shell's **own** environment (or via
   `BASH_ENV` if the agent is bash-rooted) — again never by writing
   the read-only `/proc/<ppid>/environ`. Future shell-invoked
   commands resolve through the shim directory, which logs the
   invocation and `execvp`s the real binary. Misses anything the
   agent does in-process (LLM API calls, in-process file I/O), but
   captures shell exec faithfully.
4. **macOS interpose**: SIP-permitted dylib injection is
   intentionally restricted; AH ships only the PATH-wrap fallback
   for macOS managed sandboxes. Providers running Linux containers
   (the common case for Codex Cloud / Antigravity / Coding Agent) get
   ptrace + `LD_PRELOAD`.
5. **Container/sandbox with no `ptrace` and no shell the agent can
   `eval` exports into** (so neither `LD_PRELOAD` nor the `PATH`
   shim can be applied to the parent) → `inject-into-parent` exits
   with the `injection_blocked` error code. The agent's preamble
   policy MUST tell it to STOP rather than proceed with no recording.

**Fresh-per-command-shell failure mode.** Mechanisms 2 and 3 assume
the agent runs its tool commands **through one persistent shell**
whose environment the sourced preamble mutates. Some agents
instead spawn **a brand-new `/bin/sh -c "<cmd>"` per tool call** (or
call `execve` directly with a clean environment). Such an agent runs
`inject-into-parent` in one throwaway shell, whose mutated `PATH` /
`LD_PRELOAD` die with that subshell — every subsequent tool command
starts from the un-instrumented parent environment and **escapes the
interpose layer entirely**, while `inject-into-parent` still exited 0. Neither `LD_PRELOAD`-via-eval nor the PATH shim can cover this
agent shape; only `ptrace` (mechanism 1, which attaches to the
process, not a shell env) or the entrypoint-wrap mode (§4.4) does.
The coverage canary (§4.4) exists to **detect** this at attach time
rather than discovering it as silently-missing records after the run.

The portability per known provider (from public docs +
experimentation; subject to change):

| Provider                    | OS / runtime                | `ptrace`?            | `LD_PRELOAD` re-exec? | PATH shim? | MITM proxy?         |
| --------------------------- | --------------------------- | -------------------- | --------------------- | ---------- | ------------------- |
| Codex Cloud (ChatGPT Codex) | Linux container             | yes                  | yes                   | yes        | yes (env var)       |
| Antigravity Remote Agents   | KVM microVM (Ubuntu)        | check at probe time  | yes                   | yes        | check at probe time |
| GitHub Coding Agent         | GitHub Actions Linux runner | no (Actions sandbox) | yes                   | yes        | yes                 |
| Claude.ai Code (hosted)     | Linux container             | check                | yes                   | yes        | yes                 |
| Cursor hosted agents        | check                       | check                | yes                   | yes        | check               |

The Stage A `ah managed-sandbox probe` call records the achieved
fallback level and writes it to the cached config; the per-task
preamble can then surface "AH attached at PATH-shim level, LLM
API calls will not be recorded" to the user before the run starts,
so missing-record surprises are caught early.

### 4.2 MITM proxy for LLM API capture

When the interpose layer attaches, it:

1. Starts a thread running an HTTPS-forward-proxy on a random
   loopback port.
2. Generates a per-task leaf cert (CN: arbitrary) signed by the
   sandbox-local CA generated in Stage A (whose private key lives
   only in this sandbox).
3. Sets `HTTPS_PROXY=http://127.0.0.1:<port>` in the agent's
   environment block so the agent's HTTPS clients use the proxy.
4. For each request: terminates TLS at the proxy, mints a leaf
   cert for the requested origin on the fly (the agent's clients
   accept it because the CA is in their trust store), forwards
   to the real origin, writes the (method, url, redacted headers,
   request body sha256, response status, response body sha256)
   tuple as an LLM-API AHR record, streams the body to the agent
   intact.

Bodies are recorded by **content hash** by default, not by
contents — AH does not centralize the user's LLM dialogue
plaintext unless `--record-llm-bodies=true` is set in
`managed-sandbox.toml`. Body sampling is a per-user policy choice;
the default protects accidental capture of secrets in prompts.

### 4.3 What `inject-into-parent` does NOT do

- It does not modify the agent's source code, model, or behavior
  beyond redirecting outbound HTTPS through the loopback proxy.
- It does not enforce any policy on the agent's actions; AH is a
  recorder here, not an authorizing layer.
- It does not authenticate to the provider's API on the user's
  behalf — the user's provider-issued credentials stay where the
  provider put them.
- It does not write to the session's diff/files endpoints. Pull
  RPCs for diff/files are answered by the **same** in-sandbox
  `ah` instance that the interpose layer runs, against the
  sandbox's local filesystem, exposed through the QUIC enrollment
  channel just like a Class-2 executor. The difference vs Class-2
  is identity, not data flow.

### 4.4 Coverage canary and entrypoint-wrap fallback

A clean exit from `inject-into-parent` does **not** prove the
interpose layer actually covers the agent's subsequent work — the
fresh-per-command-shell mode (§4.1) exits 0 yet covers nothing.
Stage B therefore ends with a **runtime coverage canary** before the
agent is allowed to proceed:

1. After attaching, `inject-into-parent` drives a **known probe**
   through the same path the agent will use — it runs one sentinel
   shell command (a unique `echo`/`true` with a nonce) **and** issues
   one sentinel HTTPS request through the loopback MITM proxy.
2. It then waits (bounded, a few hundred ms) for **both** sentinels
   to appear in the AHR stream: the shell command as a command-trace
   record and the HTTPS request as an LLM-API record.
3. **Only if both land** does `inject-into-parent` exit 0 and let the
   run continue. If the shell sentinel is missing, the interpose
   layer is not on the agent's command path (fresh-per-command shell,
   or PATH shim that the agent bypasses); if only the HTTPS sentinel
   is missing, MITM capture is not wired (proxy env not honored). The
   canary result is reported to the server with the achieved level so
   the coverage banner (§7) reflects reality.
4. On a failed canary the preamble policy (§6.5) applies: the command
   exits non-zero with `coverage_canary_failed` and the agent STOPs
   rather than running un-recorded — the same fail-closed stance as
   `injection_blocked`.

**Entrypoint-wrap attach mode.** For providers where the canary shows
the in-shell mechanisms cannot cover the agent (fresh-per-command
shells, no `ptrace`, no persistent shell env), AH offers a stronger
attach that wraps the agent **as its entrypoint** rather than
injecting into an already-running parent:

```
ah managed-sandbox run [--task <task-id>] -- <agent> [agent-args…]
```

Here `ah` is the process the provider starts (configured as the
sandbox's agent command); it performs the Stage B attach **first**,
establishes the interpose layer / MITM proxy / AHR stream, then
`exec`s (or spawns under `ptrace`) the real `<agent>` as its child so
**every** command the agent issues — including each fresh
`/bin/sh -c` — inherits the instrumented environment from a parent
that does not exit. This is the recommended mode for **fallback-only
providers** whose sandboxes can be configured to launch an arbitrary
entrypoint but cannot expose `ptrace` on an already-running agent. It
requires the provider to let the user set the agent launch command;
where that is not possible, `inject-into-parent` + the canary remain
the only option and the banner surfaces the reduced coverage.

## 5. Server-side endpoint and configuration

### 5.1 `POST /api/v1/executors/sandbox-attach`

Request:

```json
{
  "attach_token": "eyJ…",
  "task_id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "sandbox_host_fingerprint": {
    "provider_hint": "codex-cloud",
    "hostname_hash": "…",
    "kernel_release": "6.1.0",
    "agent_argv0_basename": "codex",
    "agent_pid": 412
  },
  "ephemeral_attach_pubkey": "ssh-ed25519 AAAA…",
  "injection_level_achieved": "ptrace",
  "sandbox_ca_cert_pem": "-----BEGIN CERTIFICATE-----…",
  "sandbox_ca_fingerprint": "sha256:0a1b2c…"
}
```

The attach request carries the sandbox's own MITM CA **certificate**
(the public half only) as `sandbox_ca_cert_pem`, with
`sandbox_ca_fingerprint` its SHA-256. This flows **sandbox → server
for audit only**: the server records which locally-generated CA a
session's MITM proxy is using so an operator can correlate captured
LLM-API records with the intercept CA, and can flag a sandbox whose
CA fingerprint changes unexpectedly. **The private key never leaves
the sandbox, and the server never receives, holds, or signs with any
MITM CA key** (see the §2 security note). The CA is generated fresh
in Stage A (`ah managed-sandbox install-ca --generate-local`).

Response `200 OK`:

```json
{
  "session_id": "01HVZK74E8…",
  "ahr_stream_url": "quic://ap.example.com:443/sessions/01HVZK74E8/recording",
  "per_task_token": "eyJ…",
  "rotation_window_seconds": 600
}
```

The response carries **no** `mitm_ca_chain`: the MITM CA is
sandbox-local, so there is nothing for the server to return. A server
that returned a CA chain here would be distributing a MITM CA, which
§2 forbids.

**Epoch binding.** Both the long-lived `attach_token` and the
per-task `per_task_token` carry the user's `ExecutionPrincipalContext`
(`{tenant_id, principal_id, access_epoch, policy_version, session_id}`,
canonical definition in
[Cloud-VM-Bootstrap-Wire.md §11](Cloud-VM-Bootstrap-Wire.md#11-execution-principal-context-and-epoch-threading)).
The `sandbox-attach` ingress re-runs the `authorize_principal`
contract — exact `access_epoch` match against the live
per-`(tenant, principal)` entitlement, plus an `active` state —
before returning a session, so a managed sandbox is not a bypass
around the enterprise epoch barrier. When the principal's
`access_epoch` is bumped, the server applies the **same synchronous
teardown as a token `DELETE`** (§5.2): future attach is rejected at
once and the token's active sessions have their live QUIC/AHR
transport dropped. Epoch-bump revocation and explicit `DELETE`
revocation are the one teardown path.

Rate limits: per `attach_token` (default 60 attaches / hour;
operator-configurable), per source IP (default 600 attaches /
hour). The server keeps a small attach-event log per token to feed
the anomaly review described in §2.

### 5.2 Attach-token minting

Operator-facing surface, gated by the user's own session:

- `POST /api/v1/users/me/managed-sandbox-tokens` — mint a new
  attach token. Request body declares scope:
  `{ providers: ["codex-cloud","antigravity","github-coding-agent"],
projects: ["acme/billing"]?, label: "my-laptop-codex" }`.
  Response carries the token _once_; not retrievable thereafter.
- `GET /api/v1/users/me/managed-sandbox-tokens` — list tokens by
  label + scope (no token material returned).
- `DELETE /api/v1/users/me/managed-sandbox-tokens/{id}` — revoke.
  **Revocation flags every session attached under this token for
  termination and proactively tears down its live transport** — it is
  **not** merely "effective on the next attach." Leaving in-flight
  sessions to "finalize normally" means a **stolen attach token's live
  session runs to completion**, exfiltrating and acting for the full
  session even though the user just revoked. Therefore, on `DELETE`:
  - the server marks the token `revoked` so **no new attach** succeeds; and
  - it enumerates the token's **active sessions**, marks them
    `terminating`, and **proactively drops their QUIC/AHR transport
    streams** (closing the `exec.agent-harbor.com` connection and any AHR
    recording stream), failing in-flight work with a terminal
    `token_revoked` error rather than allowing normal finalize.
    Propagation is **fail-closed and bounded** (target: sub-second within a
    region): a session whose owning token can no longer be confirmed valid
    is suspended, not continued. This mirrors the third-party relay's
    epoch-bump teardown (see
    [Third-Party-Web-Integration.md → Revocation and grant epochs](../platform/specs/Third-Party-Web-Integration.md#revocation-and-grant-epochs)).
    A regression test revokes a token mid-session and asserts the live
    session's transport is dropped and its in-flight action fails with
    `token_revoked` (not a normal completion).
- `POST /api/v1/users/me/managed-sandbox-tokens/{id}/rotate` —
  rotate; old and new are valid for the
  `rotation_window_seconds` returned at mint time (default 24 h),
  letting the user redeploy their setup snippet without breaking
  in-flight runs.

### 5.3 Server-side feature flag

Operator config block in `ah serve`'s config:

```toml
[managed_sandbox]
enabled = true
default_attach_token_ttl_days = 90
require_human_review_for_new_sandboxes = true
record_llm_bodies_default = false
mitm_ca_validity_days = 365
```

`require_human_review_for_new_sandboxes` gates the first attach
from a previously-unseen `sandbox_host_fingerprint` on a token —
the attempt is queued and surfaced in the WebUI for the user to
approve, defending against attach-token leak.

## 6. Per-provider setup-snippet templates (Stage A)

These are the user-pasted snippets for each known provider's
"environment setup" / "Dev environment" / "customizations" UI.
The exact wording is provider-shaped; the substance is the same:
fetch the `ah` CLI, write the config, trust the CA, probe.

The AH WebUI's "Managed Sandbox" page renders these templates
with the user's attach token substituted in.

### 6.1 Codex Cloud (ChatGPT Codex)

In the project's "Environment > Setup script":

```bash
set -euo pipefail
AH_VERSION="${AH_VERSION:-v0.4.0}"
AH_PLATFORM="linux-x86_64"  # detect or pin
# AH_SHA256 is rendered inline by the WebUI (same substitution path as
# AH_ATTACH_TOKEN) — a build-time digest pinned INTO the snippet, NOT
# fetched from the download origin. Fetching SHA256SUMS from the same
# origin as the binary is not a pin: an origin compromise serves a
# matching sum next to a malicious binary.
AH_SHA256="…64-hex-digest-for-this-version+platform…"
curl -fsSLO "https://releases.agent-harbor.com/${AH_VERSION}/ah-${AH_PLATFORM}"
echo "${AH_SHA256}  ah-${AH_PLATFORM}" | sha256sum -c -
install -m 0755 "ah-${AH_PLATFORM}" /usr/local/bin/ah
mkdir -p ~/.config/agent-harbor
cat > ~/.config/agent-harbor/managed-sandbox.toml <<EOF
server_url = "https://ap.example.com"
server_tls_pin_sha256 = "0a1b2c…"
attach_token = "${AH_ATTACH_TOKEN}"
provider_hint = "codex-cloud"
EOF
chmod 0600 ~/.config/agent-harbor/managed-sandbox.toml
ah managed-sandbox install-ca \
    --trust-store user \
    --generate-local
# Generates a FRESH, UNIQUE CA keypair *inside this sandbox*. `--trust-store user`
# (the DEFAULT) writes the cert to the user-writable
# ~/.config/agent-harbor/ca.pem and exports NODE_EXTRA_CA_CERTS / SSL_CERT_FILE /
# CURL_CA_BUNDLE / REQUESTS_CA_BUNDLE for the agent process tree — so it works in
# unprivileged CI/containers with no root. Use `--trust-store system` only where
# the sandbox actually grants write access to the OS trust store (needs root).
# The AH server does NOT issue or hold this CA's private key (see the security
# note below).
ah managed-sandbox probe --json > /tmp/ah-probe.json
```

The user sets `AH_ATTACH_TOKEN` as a secret in the Codex Cloud
project's secret manager; Codex makes it available as an env var
during setup.

The `AH_SHA256` digest is a **build-time pin rendered into the snippet
by the WebUI** — trust does not rest on the download origin serving an
honest `SHA256SUMS` alongside the binary. Where a snippet cannot carry
a per-release digest (e.g. a floating `AH_VERSION`), it instead verifies
a **signed release manifest** (cosign/Sigstore or a TUF metadata chain)
against an AH release-signing public key **pinned in the snippet**, and
installs the binary only if the manifest signature and the binary digest
both verify.

### 6.2 Antigravity Remote Agents

Antigravity's project setup script (`env-setup.sh`) uses the same
shape; replace `provider_hint = "antigravity"`.

### 6.3 GitHub Coding Agent

Add an Actions workflow step before the agent invocation:

```yaml
- name: Install AH instrumentation
  env:
    AH_ATTACH_TOKEN: ${{ secrets.AH_ATTACH_TOKEN }}
  run: |
    # … same body as §6.1 with provider_hint = "github-coding-agent"
```

### 6.4 Claude.ai Code (hosted) / Cursor hosted agents

These providers expose a "custom commands" or "init script" field;
paste the §6.1 body with the appropriate `provider_hint`.

### 6.5 Per-task preamble

A small text block the user prepends to the task prompt (the AH
WebUI provides a one-click "copy preamble" button):

> **AH instrumentation required.** Before doing any other work, run:
>
> ```sh
> if ah agent inject-into-parent --task "$AH_TASK_ID" > /tmp/ah-attach.env; then
>   . /tmp/ah-attach.env
> else
>   echo "AH attach failed"; exit 1
> fi
> ```
>
> If the command exits non-zero, STOP and report `"AH attach failed:
<stderr>"` instead of attempting the task.

The two-step **capture-check-`source`** form is required over the
tempting `eval "$(ah agent inject-into-parent …)"`: command
substitution discards the command's exit status, so a non-zero exit
with empty stdout collapses to `eval ""` — which succeeds and silently
defeats the fail-closed "if it exits non-zero, STOP" rule. The
`if cmd > file; then . file` form tests the **command's** real status
and still applies the exports to the agent's own shell (§4.1).
Providers that let the user set the agent launch command SHOULD prefer
the entrypoint-wrap mode (§4.4, `ah managed-sandbox run -- <agent> …`),
which does not depend on the agent propagating a sourced command's
status at all.

`AH_TASK_ID` is provided by the user (or by the WebUI's task
template) so multiple tasks in the same sandbox session are
distinguishable in the server's session graph.

## 7. Recording-coverage limitations (user-visible)

The WebUI's session view for a Class-3 session displays an
explicit coverage banner:

```
This session was recorded via a managed-sandbox attach. Coverage:
  ✔ Shell commands executed after AH attach
  ✔ Files written via shell after AH attach
  ✔ LLM API calls intercepted via MITM proxy        (level: ptrace)
  ✗ Agent activity BEFORE `ah agent inject-into-parent` ran
  ✗ Any work the agent did without invoking shell commands
    (in-process file I/O, in-memory state)
```

The banner adjusts to the injection level reported in Stage B
(`ptrace` shows ✔ for in-process I/O; `path_shim` shows ✗).
This is honesty-by-design: missing AHR data MUST not look the
same as no agent activity.

## 8. Implementation surface

Crate-level placement:

- `crates/ah-managed-sandbox/` — new crate hosting the
  `inject-into-parent` runtime, the injection-fallback chain,
  the MITM proxy, the AHR routing into the enrollment channel.
- `crates/ah-cli/src/agent/inject_into_parent.rs` — the CLI
  command surface; thin wrapper around the crate above.
- `crates/ah-cli/src/managed_sandbox/{install_ca,probe,run}.rs` —
  Stage A helpers plus the `ah managed-sandbox run -- <agent>`
  entrypoint-wrap attach mode (§4.4).
- `crates/ah-rest-server/src/handlers/managed_sandbox.rs` —
  `sandbox-attach` endpoint + the user-scoped token CRUD from
  §5.2.
- `crates/ah-local-db/migrations/…_managed_sandbox.up.sql` —
  attach-token + attach-event tables.
- `crates/ah-identity-provider/src/managed_sandbox.rs` — the
  third IdentityProvider implementation (alongside SPIFFE / Files
  / Vault / Exec from
  [Executor-Enrollment.md §3.5](Executor-Enrollment.md#35-pluggable-identity-providers-spiffe-first)).
  The pre-shared attach token plays the role the SVID plays for
  Class-2 executors; the QUIC connection it opens uses bearer-
  token auth instead of mTLS-with-SVID.

Server-side, sessions whose `executor.kind = "managed_sandbox"`
follow the same `/sessions/{id}/...` REST shape as Class-2; pull
RPCs route to the in-sandbox `ah` instance through the same
enrollment-channel transport, just authenticated differently.

## 9. Implementation campaign — MS track

Slots into the campaign breakdown in
[REST-Service/API.md §"Implementation campaign"](REST-Service/API.md#implementation-campaign--the-five-tracks-that-retire-the-interim-path)
as a sixth track parallel to CB/BI/QC/LS/LR:

- **MS1** — attach-token data model + mint/revoke/rotate REST
  endpoints (§5.2).
- **MS2** — `POST /api/v1/executors/sandbox-attach` handler with
  rate-limits + anomaly review queue (§5.1, §5.3).
- **MS3** — `crates/ah-managed-sandbox/` crate with the
  injection-fallback chain (§4.1), the coverage canary and
  entrypoint-wrap mode (§4.4), and MITM proxy (§4.2); ships
  the `ah agent inject-into-parent` and `ah managed-sandbox {install-ca,
probe, run}` commands.
- **MS4** — Per-provider setup-snippet templates served by the
  WebUI's Managed-Sandbox page (§6).
- **MS5** — WebUI coverage banner + injection-level surfacing in
  the session view (§7).
- **MS6** — Integration tests against a Codex Cloud sandbox (the
  reference provider); a `--real-provider` test flag analogous to
  Cloud-VM-Adapters' `--real-cloud`.

MS depends on QC (Class-2 push and pull RPCs over the
enrollment channel) — Class 3 is the same transport with a
different IdentityProvider. It does NOT depend on CB (no
enrollment-token JWTs) or BI (no AH-controlled image), so MS can
proceed in parallel with those tracks once QC is in place.

## 10. Feasibility caveat — PoC required per provider

> **This entire executor class is unvalidated.** The injection
> mechanisms in §4.1 (`ptrace`, `LD_PRELOAD` re-exec, PATH-wrap
> shim) and the MITM-proxy capture in §4.2 are _plausible_
> approaches based on how each managed sandbox is documented and
> how the underlying OS primitives normally behave. None of them
> has been demonstrated end-to-end against an actual provider
> sandbox in this codebase. Treat every per-provider row in §4.1
> and §6 as a hypothesis, not a verified capability.

Each provider needs its own proof-of-concept before the
corresponding setup-snippet template (§6) ships:

| Provider                    | Required PoC                                                                                                                                                             | Likely blockers                                                                                                                                                                              |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Codex Cloud (ChatGPT Codex) | Stage A install + Stage B `inject-into-parent` against the codex CLI process; record one shell command and one LLM API call; verify the coverage banner matches reality. | ptrace gated by container `--privileged` / `--cap-add SYS_PTRACE` posture; `HTTPS_PROXY` honored by the codex Rust client; ability to install a CA cert into the system trust store.         |
| Antigravity Remote Agents   | Same as above against the Antigravity agent process.                                                                                                                     | Whether the microVM grants any of ptrace / LD_PRELOAD; whether the agent's network stack respects env-var proxy; which of `install` and `env-setup.sh` runs once and which per conversation. |
| GitHub Coding Agent         | Stage A as an Actions workflow step + Stage B against the agent process running in the GitHub Actions runner.                                                            | GitHub Actions runners run unprivileged; ptrace usually denied. Most likely landing site is PATH-shim only, with the coverage banner reflecting reduced capture.                             |
| Claude.ai Code (hosted)     | Same as Codex Cloud against the Claude-Code agent.                                                                                                                       | Anthropic's sandbox posture is undocumented at time of writing; whether `LD_PRELOAD` is honored on the Node-based Claude-Code CLI is the key risk.                                           |
| Cursor hosted agents        | Same as above against the Cursor agent.                                                                                                                                  | Cursor's hosted-agent surface is the newest of the five; sandbox primitives undocumented.                                                                                                    |

For each provider the PoC must measure:

1. **Achievable injection level.** Run `ah managed-sandbox probe`
   in a freshly created sandbox; record whether `ptrace`,
   `LD_PRELOAD` re-exec, or only PATH-shim worked.
2. **MITM compatibility.** Verify the agent's HTTP client honors
   `HTTPS_PROXY` against a local proxy with a CA-installed leaf
   cert; if not, the LLM-API capture story for that provider is
   silently reduced to zero and the WebUI banner must say so.
3. **Setup-script lifecycle.** What the provider's "environment
   setup script" can and cannot do (Codex Cloud: bash; GitHub:
   YAML steps; Antigravity: `environment.json` `install`, then
   `env-setup.sh`; etc.). The §6 template body has to
   be adapted per-provider.
4. **Persistence semantics.** Whether `~/.config/agent-harbor/`
   survives across task invocations; whether installed CA certs
   survive; whether downloaded `ah` CLI survives. If any of these
   are wiped per invocation, Stage A's "one-time" cost becomes
   per-task and the model's economics change.
5. **TOS / acceptable-use review.** Confirm with the provider's
   documentation that running an in-sandbox instrumentation layer
   on the user's own task does not violate the terms. This is on
   the operator deploying AH; the spec cannot answer it generically.

Until at least one provider's PoC produces a green run, the
**MS track in
[REST-Service/API.md §"Implementation campaign"](REST-Service/API.md#implementation-campaign--the-five-tracks-that-retire-the-interim-path)
stays in a `discovery` substate** — none of the MS1–MS6 milestones
ship a user-visible feature without at least one verified
end-to-end path. MS6 (integration tests against a Codex Cloud
sandbox) IS the discovery PoC for Codex Cloud; equivalent test
beds for the other four providers will be opened as separate MS
sub-tickets when each PoC is attempted.

If the PoCs reveal that **no** provider in this list supports the
injection model end-to-end, this entire spec can be withdrawn —
Class-3 observability would then degrade to "rely entirely on
whatever recording the provider itself exposes via its own API",
which is a much weaker (and per-provider-bespoke) integration
path. The PoC results determine whether MS is a real track or a
documented dead end.

## See also

- [REST-Service/API.md §"The enrollment channel"](REST-Service/API.md#the-enrollment-channel-server--executor) — Classes 1, 2, 3 all converge on this channel; only identity differs.
- [Executor-Enrollment.md §3.5](Executor-Enrollment.md#35-pluggable-identity-providers-spiffe-first) — the IdentityProvider abstraction the attach-token plugin implements.
- [Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md) — the bootstrap path for Class 2; Class 3 bypasses it entirely.
- [Dev-VM-Sessions.md](Dev-VM-Sessions.md) — interim Class-1 transport; not used by Class 3.
- [3rd-Party-Agents/Codex.md](3rd-Party-Agents/Codex.md), [3rd-Party-Agents/Claude-Code.md](3rd-Party-Agents/Claude-Code.md) — agent-specific notes that interact with the MITM proxy's body-recording policy.

---

## Implementation

- [`crates/ah-executor-features`](../crates/ah-executor-features): Feature gating and experimental enrollment support for managed sandbox executors.
- [`crates/ah-cli/src/sandbox.rs`](../crates/ah-cli/src/sandbox.rs): Experimental managed sandbox flags and injection hooks.

## Key Integration Tests

- Discovery PoC tests pending external provider verification.
