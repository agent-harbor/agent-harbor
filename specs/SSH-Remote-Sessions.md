---
title: SSH Remote Sessions
status: Draft
last_updated: 2026-11-19
---

<!-- cspell:ignore agentharborfs interpose conpty StreamLocal openpty SCM dyld pwrite pread lseek thrussh ahr cmdtrace connectx -->

# SSH Remote Sessions

## Authoritative Requirements

Namespace `SRS`. SRS-AREQ1 and SRS-AREQ2 are operator decisions of 2026-11-11
about the Layer 3 real-agent matrix (§10, `crates/ah-cli/tests/remote_agent_matrix.rs`).
They settle the two "needs a decision" points of
`issues/2026-11-03-remote-agent-matrix-real-agent-cells-fail-on-macos-each-for-a-missing-agent-credential-or-provider-setting.org`
(sections "Decision needed" and "The mock native-TUI cell", 2026-11-08).
SRS-AREQ3 (where the Linux runs happen) and SRS-AREQ4 (the macOS trust path
for goose and codex) are operator decisions of 2026-11-17 about the same
matrix.

### SRS-AREQ1: The real-agent cells of the remote agent matrix go through the MITM capture path `[status:approved]`

◐ Partly implemented. The capture's connect redirect can now fail closed
(`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED`, [LLM-Request-Capture.md](LLM-Request-Capture.md)
§ Transparent interpose/MITM path), and every capture chain of the matrix sets
it, so a process carrying the native shim cannot open a TCP connection
(`connect(2)` and its macOS extended variant) to a host the redirect does not cover.
UDP, a Linux TCP Fast Open `sendto(2)` and direct system calls are outside
those hooks. The Node connect shim honours the same variable, so a Node agent
(qwen, gemini, cursor) cannot open a `net.Socket` TCP connection to such a host
either; UDP and native addons are outside it. A non-Node subprocess of a Node
agent carries the native shim, which propagates from the capture wrapper to
every descendant. The Node shim's tests pass on macOS (m3, 2026-11-14) and on
Linux (`nixos-ci-bare-001`, 2026-11-18, `a997a163b39`): `node_connect_redirect`
6 of 6, `connect_redirect` 6 of 6 (its two `connectx` cases are macOS-only),
`connect_redirect_mitm` 4 of 4, and 4 of 4 again with
`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED=1` set on the whole run, and the
command-trace shim's `net_redirect` unit tests 3 of 3. The in-test socket poller is in place: every real-agent cell and
every native-TUI cell runs its `ah agent record` chain under
`crates/ah-cli/tests/common/socket_watcher.rs`, which samples, every 200 ms,
the internet sockets of that process and its descendants, and of the cell's
remote side: the loopback sshd and the session daemon, which detaches from
its ssh session and runs the agent's forwarded commands. Processes are found
by walking the process table from those root PIDs, never by name (`lsof` on
macOS, `/proc/<pid>/fd` and `/proc/<pid>/net/{tcp,udp}[6]` on Linux). The
cell fails on any socket with an endpoint that is neither loopback nor
unspecified, naming the process, the endpoint and the time, and on any
sample that could not be taken. It polls, so a connection
opened and closed between two samples is not seen, nor is the destination of
an unconnected UDP `sendto(2)`: the fail-closed redirect is the primary guard
and the poller a backstop. Its Linux path passes live on Linux
(`nixos-ci-bare-001`, 2026-11-18, `a997a163b39`): the nine
`socket_watcher::tests` of `remote_agent_matrix`, among them the live test that
finds, through `/proc`, a grandchild's UDP socket connected to TEST-NET-1 and
ignores an unrelated process, and every mock cell of the matrix, which runs
under it (the whole matrix: 40 run, 25 exercised and passing, 15 real-agent
cells returning with their tracked skip, below). The macOS trust
path for the platform-verifier agents is in place (SRS-AREQ4), and the goose
and codex ACP cells pass on macOS through the capture (m3, 2026-11-17), so
`real_agent_launch_is_hermetic` now lists the grok, cursor, goose and codex
ACP launches on macOS. Every real-agent ACP cell also checks both capture
shims' connect logs (`AH_CMDTRACE_CONNECT_REDIRECT_LOG` and the Node shim's
log, `crates/ah-cli/tests/common/connect_redirect_log.rs`): it fails on any
refused connect and on any connect that left the host without a redirect
(cursor's cells keep npm offline, so the `npx` that starts its TypeScript
language server makes no registry connect), and unless its agent reaches the capture through proxy variables (grok) it must
show its provider connects redirected. On Linux (`nixos-ci-bare-001`,
2026-11-18) the gate is open for the cursor, goose, codex and claude ACP
launches: their cells passed under an external sandbox (a network namespace
with only loopback, the developer's agent directories and the session's
runtime directory covered by empty mounts), with every connect in the shims'
logs redirected, the capture log answered by the scripted backend and a clean
socket watcher, and again in a normal run of the whole matrix (45 run, all
passing: the cursor consent cell, both goose cells, both codex `native_exec`
cells and the claude marker cell exercised, 9 real-agent cells returning
with their tracked skip). The macOS cursor, goose, codex and grok ACP cells
pass with the connect-log check too (m3, 2026-11-18;
`e2e_grok_question_round_trip` took its own tracked skip on the ACP client
watchdog, as before). On Linux the gate is also open for the qwen ACP
launch (`nixos-ci-bare-001`, 2026-11-25): outside the external sandbox its
marker cell had failed twice on refused connects to the second address of a
DashScope host the launch-time resolution had not seen; the native shim now
also redirects every address a routed host resolves to in the agent's own
process (host rules, [LLM-Request-Capture.md](LLM-Request-Capture.md)
§ Transparent interpose/MITM path), and with it the cell passed three runs
out of three outside the sandbox and three out of three inside it, the
sandbox's hosts file naming both DashScope addresses (their order swapped on
one run), with every DashScope connect redirected and none refused;
`e2e_qwen_question_round_trip` ran inside it with every connect redirected
and took its tracked skip on a question-registry refusal the issue records. Not yet done: the
refusal for processes outside both shims (the static grok, which stays gated
on Linux, and images that drop the preload, such as SIP-protected macOS
binaries), and the per-agent runs for the other agents and for claude on macOS; the issue
records each reason. Each `remote_agent_matrix` cell that runs a real
third-party agent reaches the scripted model backend through the production
transparent request capture: the capture wrapper's connect redirect and its
TLS MITM with the per-session CA
([LLM-Request-Capture.md](LLM-Request-Capture.md)), with no base-URL override.
The cell does not point the agent at the backend through the agent's own
provider settings (`ANTHROPIC_BASE_URL`, `OPENAI_HOST` and the like) with fake
credentials, as `session_migration_cli` does for Claude Code. This supersedes
step 3 of the M12 description in the test file's header ("the agent's
**provider base URL pointed at the proxy**").

Rationale: the cells exist to prove that a real agent launched the way
production launches it works over `ah ssh`. A base-URL override would skip
transparent capture, the path production uses, so a cell could pass while
that path is broken. The decision accepts the work the issue lists for it:
a redirect that covers every host each agent dials and refuses instead of
falling through to the real host (the claude and qwen cells made
non-redirected `*:443` connects), and, on macOS, a trust path for agents
that verify TLS with the platform verifier (goose, codex) that a test can
use without the login keychain.

Observed when it holds: a real-agent cell that passes shows the agent's
model requests in the capture log, answered by the scripted backend; the
agent's environment carries no provider base-URL override; and a poller on
the cell's process tree sees no non-loopback socket (`socket_watcher.rs`,
above). Until then the cells
stay gated by `real_agent_launch_is_hermetic` and record a tracked skip that
names the issue.

### SRS-AREQ2: The mock native-TUI cell makes a scripted model turn `[status:approved]`

✓ Implemented; passes on macOS (2026-11-14, m3) and on Linux
(`nixos-ci-bare-001`, 2026-11-18, `a997a163b39`, SRS-AREQ3): both
`remote_agent_matrix_native_tui_command_lands_on_real_remote_fs` and
`remote_agent_matrix_native_tui_routing_is_decisive`, the mock finding the
command-trace shim in `/proc/self/maps` before it dials. The mock
is `mock-native-agent` (`crates/mock-agent/src/bin/mock-native-agent.rs`),
launched as the codex binary inside the production capture wrapper against the
scripted `llm-api-proxy test-server` backend; the companion negative cell
disables the shim's rewrite and asserts the declared command ran locally.
The capture log (`captures.ndjson`) records exchange metadata, not bodies, so
the cell reads the scripted request there (both model requests to
`api.openai.com`, routed to the backend) and the tool call in the agent's
recorded output, next to the shim's allowlist decision.
`remote_agent_matrix_native_tui_command_lands_on_real_remote_fs`
drives a mock native agent that makes one model request through the capture
wrapper to the scripted backend, receives the marker command as a declared
tool call, and executes it. The command reaches the remote command-exec
service because the capture proxy allowlisted it (milestone M20,
[Proxy-Driven-Command-Routing.md](Proxy-Driven-Command-Routing.md)), and the cell proves that a declared native command lands on
the remote. The mock is an executable the command-trace shim can interpose
on macOS, not a `#!/bin/sh` script: `/bin/sh` is SIP-protected there, so dyld
drops the shim and the script's own `exec` is never seen.

Rationale: since M20 a native agent's command routes to the remote only when
the model declared it through the capture proxy, and an undeclared exec runs
locally. Today's mock has no model turn, so the routing it asserts is not the
one specified, and it fails deterministically on macOS once `ah agent start`
no longer re-routes its own capture wrapper ("the edit leaked onto a LOCAL
path"). Of the issue's three options this is option 1; re-scoping the cell
to an undeclared self-exec that stays local (option 2) and changing what a
native launch without capture routes (option 3) were not taken.

Observed when it holds: the cell passes on macOS and Linux; the marker on the
real remote filesystem carries the daemon-injected `AH_REMOTE_EXEC_NONCE`; the
capture log holds the scripted request and its tool call; and the shim log
shows the marker command allowed by the allowlist. The companion
`remote_agent_matrix_native_tui_routing_is_decisive` still fails the
positive assertions when the shim is disabled.

### SRS-AREQ3: The open Linux runs of this matrix run on `nixos-ci-bare-001`, at normal parallelism `[status:approved]`

✓ In effect; the open runs ran on 2026-11-18 at `a997a163b39`. Code pushed
from the session's machine over SSH into the agent's own work directory on the
host; the repository's dev shell (`nix develop`); each run `cargo nextest run
-p <package> --test <binary>` (or `--lib -E <filter>`) through
`scripts/run-test-suite.sh`, `scripts/with-ephemeral-postgres.sh` and
`scripts/rust-test-binary-env.sh`, as `just test-rust-package-focused` runs
it, at normal parallelism, under a host load average of 40 to 100. The
results are recorded in SRS-AREQ1, SRS-AREQ2 and SRS-AREQ4, in
[Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md) §5.2
and in the issues they concern. What did not run on Linux until 2026-11-18:
the real-agent cells, gated until then (SRS-AREQ1, which records the runs
that opened the gate for four of them and why the others stay gated). Two
pieces of the host's own configuration still reached the runs: its
per-account managed file (`/etc/agent-harbor/users/<account>.toml`, from the
host's NixOS configuration) declares a server to enroll in, which the launcher tests'
private daemons loaded until `ah-test-private-daemon`'s `private_daemon_env`
named an absent `AH_MANAGED_CONFIG` (2026-11-18; `launcher_muse_basic_scenario`
caught the daemon dialling that server; the same
`ah_test_private_daemon::no_managed_config` now also covers `ah-cli`'s test
harnesses and the `launcher_empty_start` fixture), and `launcher_muse_basic_scenario`
ran the `muse` of the host's user profile, which the dev shell does not
provide.

Operator decision of 2026-11-17, corrected by the manager on 2026-11-17
(guide `3c74d07`). The Linux runs SRS-AREQ1 and SRS-AREQ2 still lacked (the
Node connect shim's tests, the socket poller's Linux path, the mock native-TUI
cell and the real-agent cells), and the Linux sandbox checks of the same
campaign that had not run, all run on `nixos-ci-bare-001`, a shared Linux host
with 62 GiB of RAM. On that host:

- cargo builds and tests run at normal parallelism: no shared `flock` and no
  `-j 4` cap. The shared heavy-build lock (`flock ~/.promote-heavy.lock`) and
  the cap of 4 belong to `nixos-ci-bare-004`, not to this host;
- the runs use the repository's own Nix dev shell (`nix develop`), in the
  agent's own work directory on the host, not a checkout another session
  uses; a lean Nix shell with the pinned toolchain and plain cargo is the
  fallback when the dev shell cannot be entered, and the result says which
  was used;
- the code reaches the host from the session's machine (a push over SSH or a
  bundle), so no credential of the operator is copied there;
- a run kills only the PIDs it started, never other processes by name.

The host is reached over its LAN lease address, from a session that has LAN
access. The lease can move, so the address is not recorded in the specs or
the tests. When the host stops answering at the address in hand, the agent
asks the operator for the current one; it does not scan the LAN for it.

Rationale: the campaign's Linux checks were not run for want of a Linux
host that a session may load with a full cargo build. This host has the
memory for one at normal parallelism, so the lock and the cap, which protect
the smaller `nixos-ci-bare-004`, would only slow the runs. Dependencies come
from the repository's dev shell, as on every other host, so a result does not
depend on the host's own configuration. Killing by PID and not by name keeps
one session from ending another's run. Asking instead of scanning keeps a
session from probing a LAN it was not pointed at.

Observed when it holds: each Linux result recorded for SRS-AREQ1, SRS-AREQ2
or the sandbox checks names `nixos-ci-bare-001`, the date, the commit tested
and the command it ran; no recorded run used another Linux host or a scan of
the LAN. The test-suite resource guidance
([AH-Test-Resource-Profile.md](AH-Test-Resource-Profile.md)) refers here for
this host.

### SRS-AREQ4: On macOS, goose and codex reach the capture through an explicit proxy and a CA file before any SecTrust hook `[status:approved]`

◐ Implemented on macOS through the CA-file route. On Linux the goose and
codex ACP cells run since 2026-11-18 (SRS-AREQ1) and pass through the same
production capture (`nixos-ci-bare-001`). **No `SecTrust`
hook was built**: the CA files were enough for every goose and codex cell,
so nothing was left for a hook to cover. Each agent gets its own CA-file
variable naming the per-session CA, because neither platform verifier reads
`SSL_CERT_FILE` on macOS: `GOOSE_CA_CERT_PATH` for goose (decision Q53) and
`CODEX_CA_CERTIFICATE` for codex. The production capture wrapper sets them
(`llm_api_proxy::trust_env::TrustEnvFlags::for_agent`, `raw-tls-mitm-launch
--inject-goose-ca` / `--inject-codex-ca`), for a native launch of the agent
and for an `--agent acp` launch whose `--acp-agent-cmd` names it; the matrix
sets neither, so its cells pass only through that production setting.
Before this, a production capture of goose on macOS, and of codex behind
the ACP client, did not set the variable and would have failed TLS. The
goose and codex ACP cells pass on m3 (2026-11-17) with their model requests
to `api.openai.com` in the capture log, answered by the scripted backend,
the fail-closed redirect on and a clean socket watcher.

**Chosen route: the CA file over the transparent capture.** Manager
decision of 2026-11-17 22:50, under the operator's instruction below ("no
SecTrust hook if a proven trust route works"): each agent's own CA-file
variable, set over SRS-AREQ1's transparent capture, is the route for goose
and codex, so neither a `SecTrust` hook nor `HTTPS_PROXY` is needed. Both
agents are dynamic executables the native shim loads into, so the
transparent connect redirect already carries their connections to the
capture, and proxy variables would not change which CA a verifier trusts.
The explicit proxy described below remains only a fallback, for a goose or
codex build the connect redirect cannot carry. On Linux the cells run and
pass (SRS-AREQ1, SRS-AREQ3).

Operator decision of 2026-11-17, on the macOS trust
path that SRS-AREQ1 leaves open for the agents that verify TLS with the
platform verifier (goose and codex): "A SecTrust shim hook is acceptable,
BUT ... If the matrix cells can use the proven explicit-proxy + CA-file
route, use that and skip the hook; build the SecTrust hook only for what that
route cannot cover, and report which it was."

The goose and codex cells of the remote agent matrix on macOS first use the
explicit-proxy route: the cell gives the agent `HTTPS_PROXY` naming the
capture's MITM listener and `SSL_CERT_FILE` naming the per-session CA
(`GOOSE_CA_CERT_PATH` as well, for goose), as the credential-switching probes
already do for both agents
([Codex.md § Credential switching](3rd-Party-Agents/Codex.md#credential-switching),
[Goose.md § Credential switching](3rd-Party-Agents/Goose.md#credential-switching)).
A shim hook on the platform's `SecTrust` evaluation, trusting the per-session
CA inside the agent process, is built only for a cell or a connection that
route cannot carry. The work that lands records, per agent, which route its
cells use, and why the route was not enough where the hook was built.

This does not relax SRS-AREQ1's "no base-URL override". An explicit proxy is
not a base-URL override: the agent still dials its real provider host, by
name, and asks the proxy for a tunnel to it; the capture MITMs that request
with the per-session CA, as the transparent connect redirect would. A
base-URL override instead points the agent at another host, so the capture
path is skipped. The proxy variables name the capture, never the scripted
backend, and the fail-closed connect redirect stays on for every other
connection the agent opens.

Rationale: the explicit-proxy route is proven for both agents (the
credential-switching probes run through it) and needs no new code in the
command-trace shim. A `SecTrust` hook would be new interposition on a
security API, so it is built only where the proven route falls short, and
its scope is then the part that needs it.

Observed when it holds: a passing goose or codex cell on macOS shows the
agent's model requests to its real provider host in the capture log,
answered by the scripted backend, with no provider base-URL variable in the
agent's environment and no login keychain item added; and the change that
makes it pass states, per agent, whether the cells use the explicit-proxy
route alone or a `SecTrust` hook, and for what.

## 1. Overview

This spec describes **running an Agent Harbor agentic session against a remote
machine** — the agent (and the `ah` driver) runs on the _local_ machine, but the
filesystem it sees and the commands it launches resolve on a _remote_ machine.
The user-facing command is **`ah ssh user@host …`** (with transport flavours, see
§1.2); it is the remote counterpart of `ah task`.

The mechanism reuses the **client side** of Agent Harbor's existing interpose
machinery — the AgentHarborFS interpose shim that intercepts the agent's file syscalls,
and the command-trace shim that intercepts the agent's launched commands — but
points them at a **remote session daemon** reached over an SSH-tunnelled channel
instead of a local one. The agent's file ops and commands are forwarded to the
remote; their results (stdout/stderr/exit, streamed bytes, FS responses) come
back. The local machine contributes the agent process and the two shims; the
remote machine is the source of truth for files and execution.

The key design point is that **the server side is pluggable** (§1.1). By default
the remote daemon runs in **in-place mode**: a custom server that carries the
forwarded file operations and commands **directly onto the remote's real
filesystem** — no overlay, no sandbox. The remote's own working tree _is_ the
workspace, so nothing needs to be synced or populated. The AgentHarborFS-overlay and
sandbox behaviors are opt-in knobs layered on top of the same transport.

### 1.1 Server modes (the pluggable backend)

The client-side interpose protocol (`agentharborfs-proto`'s handle-based `FsRequest`
verbs + the command-exec service) is identical across modes; only the daemon's
**backend** differs:

| Mode              | Default?                   | FS backend                                                                                                        | Command backend                                                                               | Use                                                                     |
| ----------------- | -------------------------- | ----------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| **in-place**      | ✅ yes                     | forwarded `FsRequest` ops are performed **directly on the remote real filesystem** (real `open`/`read`/`write`/…) | commands run directly on the remote against its real FS                                       | the common case: operate on a checkout that already lives on the remote |
| **agentharborfs** | opt-in (`--agentharborfs`) | the embedded AgentHarborFS overlay (`FsCore`) — copy-on-write, snapshots, branches                                | remote children interpose to the daemon's loopback FS socket so they share the overlay (§4.6) | isolation / snapshotting on the remote                                  |
| **sandbox**       | opt-in (`--sandbox …`)     | agentharborfs overlay + the platform sandbox profile                                                              | sandboxed exec                                                                                | confined remote sessions                                                |

In-place mode is the simplest and the default: because both the agent's
forwarded file ops and the remotely-executed commands hit the **same real remote
filesystem**, consistency is automatic and no workspace population is required.
The agentharborfs/sandbox backends are the M2/M3 overlay path, now reframed as the
opt-in isolated variants.

### 1.2 Command and transport flavours

`ah ssh` is the SSH-transport entry point and covers **Linux and macOS** remote
targets (macOS ships standard OpenSSH; Apple has no separate command-execution
protocol). A sibling **`ah winrm`** targets **Windows** hosts over WinRM (Windows
Remote Management) where SSH is not available or not preferred. The flavours share
the session model, the daemon, and the modes above; they differ only in the
transport/auth and the per-OS injection + PTY backends.

### 1.3 v1 scope (decided)

- **Default mode: in-place, no sandbox.** Files and commands are forwarded and
  applied directly to the remote's real filesystem. `--agentharborfs` / `--sandbox`
  select the overlay/sandboxed backends.
- **Invocation:** `ah ssh user@host[:port] …` (and `ah winrm …` for Windows).
  `ah task --remote …` is retained as an alias.
- **Provisioning:** the daemon and (for overlay/sandbox modes) the interpose shim
  are provisioned on the target. The provisioner uploads them over the transport
  **or downloads them from a release URL on the target itself** (§4.3) — useful
  when the local host lacks a binary matching the remote OS/arch.
- **Remote target platforms:** Linux and macOS over `ah ssh`; Windows over
  `ah winrm`. The milestone plan sequences Linux → macOS → Windows.

## 2. Goals and Non-Goals

### Goals

- Run any supported coding agent locally while its files and commands resolve on
  a remote host, with byte-identical recording (`.ahr`) and follower/session
  behavior to a local interpose session.
- Reuse the existing SSH machinery (`ah-remote-exec`, `ah-ssh-bridge`), the
  AgentHarborFS interpose protocol (`agentharborfs-proto`), the AgentHarborFS daemon
  (`agentharborfs-daemon`), and the passthrough recorder (`ah-recorder`) rather than
  building parallel stacks.
- Support all three SSH-server OSes (Linux, macOS, Windows).
- Keep the transport free of any inbound network listener on the remote: tunnel
  the existing socket protocol through SSH rather than opening TCP ports.

### Non-Goals

- **No new wire protocol for the happy path.** We extend `agentharborfs-proto` and the
  recorder relay (`TaskManagerMessage`); we do not invent a replacement.
- **Not the managed-sandbox / enrollment path.** `Managed-Agent-Sandbox-Executor`
  and `Executor-Enrollment` describe provider-owned VMs reached via QUIC/HTTP
  CONNECT. This feature is _ad-hoc, user-initiated SSH_ to a host the user can
  already `ssh` into. Integrating with the enrollment tunnel is future work
  (§11).
- **No transparent local file caching in v1.** Every file op crosses the
  network. Caching/batching is an explicit performance follow-up (§8, §11).
- **No remote provisioning of the OS.** We assume a reachable transport (SSH or
  WinRM) and a writable working directory exist. We provision only our own
  binaries (daemon, and the interpose shim for overlay/sandbox modes) — uploaded
  over the transport or fetched from a release URL on the target (§4.3).
- **Not generic SSH/WinRM administration.** `ah ssh` / `ah winrm` are
  project-session launchers. They are not replacements for arbitrary remote
  shell administration, remote package management, or general-purpose WinRM/SSH
  command runners.

## 3. User-Facing UX

```
ah ssh user@host[:port] \
       [--key <path> | --password | --agent] \
       [--workdir <path>] \
       [--agentharborfs | --sandbox <profile>] \
       [--starting-point <auto|clean|dirty|ID> | --from-snapshot <ID>] \
       --agent claude -- "implement the feature"

ah winrm user@host  …            # Windows targets (WinRM transport)
ah task --remote user@host  …    # retained alias for `ah ssh`
```

- `ah ssh user@host[:port]` opens a remote session over SSH (Linux/macOS). By
  default it runs in **in-place mode, no sandbox** — file ops and commands apply
  directly to the remote's real filesystem under `--workdir` (default: the
  remote login directory). `ah winrm` is the Windows/WinRM sibling.
- Auth flags mirror the transport's `AuthMethod`: key file (default, via `--key`
  or SSH config), password, or agent.
- **Mode knobs** (opt-in, off by default): `--agentharborfs` runs the remote daemon
  with the AgentHarborFS overlay (CoW + snapshots); `--sandbox <profile>` adds the
  platform sandbox. These select the overlay/sandboxed server backends (§1.1).
- `--workdir <path>` is the remote directory the session operates in (in-place
  mode) or roots the overlay at (agentharborfs mode).
- Starting-point selectors are parsed on `ah ssh`, `ah winrm`, and the retained
  `ah task --remote` alias so all three surfaces share validation:
  - In default in-place mode, omitting a selector means "use the existing remote
    workdir." This is not a managed dirty starting point and does not capture,
    populate, or restore a workspace. Supplying `--starting-point …` or
    `--from-snapshot …` in in-place mode is rejected with a typed error.
  - In remote `--agentharborfs` / `--sandbox` mode, omitting a selector is allowed and
    recorded as an overlay session with no managed starting point.
  - Explicit selectors in remote `--agentharborfs` / `--sandbox` mode are currently
    deferred: the command returns a typed unsupported error with remediation to
    omit the selector for now or use local/VM/devcontainer managed starting
    points until a remote AgentHarborFS starting-point provider is wired.
- The OS is probed (`uname` / Windows equivalents) to choose the injection
  mechanism, shell, and PTY backend; `--os` overrides the probe.

Everything downstream of launch — recording, the dashboard TUI,
`ah show-sandbox-execution` followers — is unchanged: the local session writes
the same `.ahr` and exposes the same session socket.

## 4. Architecture

### 4.1 Topology

```
  LOCAL machine                                    REMOTE machine (SSH server)
  ───────────────────────────────                  ──────────────────────────────────
  ah task --remote ...                             ah-remote-session-daemon (remote mode)
    │  spawns agent with both shims                  ├── AgentHarborFS FS service  (agentharborfs-core)
    │                                                ├── command-exec service (ah-recorder PTY)
    ▼                                                └── local UDS (loopback) for remote children
  agent process
    ├─ agentharborfs-interpose-shim ──┐                          ▲                 ▲
    │   (file syscalls)         │ forwarded UDS            │ FS RPC          │ spawn/stream
    └─ ah-command-trace-shim ───┤  (ssh StreamLocal)       │ (FD-less)       │ (PtyEvent)
        (process creation)      └──────── SSH ControlMaster ──────────────────┘
                                          (multiplexed channels)
    ▼
  ah agent record --passthrough  ──(PtySource::Remote)──> remote command-exec service
    └─ writes .ahr, serves session socket / followers
```

Key property: the agent's _own_ file syscalls cross the network (forwarded UDS),
but processes spawned on the remote run their file syscalls against the remote
daemon's **loopback** UDS — fast, and crucially the **same AgentHarborFS instance** the
agent sees. Consistency is preserved without any network round-trip for
remote-side I/O.

### 4.2 Reuse map (what exists vs. what is new)

| Concern                             | Reuse                                                                                                                                                                                         | New work                                                                                                                                                                                 |
| ----------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SSH connect / auth / multiplexing   | `ah-remote-exec` (`RemoteExecutor`, `SshRemoteExecutor`, `ControlMaster`), `ah-ssh-bridge` (`SshSession::open_tunnel`)                                                                        | A Unix-socket forward helper (OpenSSH `StreamLocalForward`) layered on the existing ControlMaster                                                                                        |
| Deploy daemon binary                | `ah-remote-exec::copy_to` (SCP), `ah-vm-provision` step pattern                                                                                                                               | A "deploy + launch remote-session daemon" step                                                                                                                                           |
| FS interpose protocol               | `agentharborfs-proto` — incl. the already-defined handle-based `FsRequest::{Open,Create,Close,Read,Write,GetAttr,Mkdir,Unlink,ReadDir}` / `FsResponse::{Handle,Data,Written,Attrs,...}` union | Wire `FsRequest::Read/Write` end-to-end (it exists in the proto but is **not** handled in the daemon interpose loop today); a shim "remote mode" that never uses `FdOpen`+SCM_RIGHTS     |
| FS daemon                           | `agentharborfs-daemon` (`AgentHarborFsDaemon`, `handle_client_connection`), `agentharborfs-core` (`FsCore`)                                                                                   | A remote-session daemon binary/mode that bundles the FS service + command-exec service and negotiates a `remote` capability in the handshake                                             |
| Command interception                | `ah-command-trace-shim` (`PassthroughConfig::rewrite`)                                                                                                                                        | A flag that routes the rewrite to a remote-aware recorder mode (no change to interception itself)                                                                                        |
| PTY spawn + stream                  | `ah-recorder` (`PtyRecorder`, `PtyEvent`, `PassthroughRecorder`, `PtySource::{Spawned,External}`, `from_pty_master`, `run_external_pty`)                                                      | `PtySource::Remote` + `run_remote_pty` that maps a network `PtyEvent` stream into the existing event loop; the remote daemon hosts the _spawn_ side using the same `ah-recorder` backend |
| Follower / recording / relay        | `ah-core::task_manager_wire::TaskManagerMessage`, `ah-recorder` writer + session socket + backlog                                                                                             | none (downstream unchanged)                                                                                                                                                              |
| macOS PTY-across-boundary precedent | `ah-fs-snapshots-daemon` stdio-mode-3 PTY forwarding + `TaskManagerMessage` relay                                                                                                             | generalize the pattern from "another local user" to "another host"                                                                                                                       |

### 4.3 Transport: deploy + SSH socket forwarding

We avoid any inbound listener on the remote. Two sub-decisions:

**Deployment.** Use `ah-remote-exec::copy_to` (SCP under the existing
ControlMaster) to upload an `ah-remote-session-daemon` binary matched to the
remote OS/arch into a per-session remote scratch dir. We resolve the remote
OS/arch by probe (`uname -sm` on POSIX, `$PROCESSOR_ARCHITECTURE`/`ver` on
Windows). Binary provenance and signing are covered in §7.

**Channel.** The daemon listens on a **remote Unix-domain socket** (named pipe
on Windows — see §6). We forward it to a **local Unix-domain socket** using
OpenSSH `StreamLocalForward` (`ssh -L /local/sock:/remote/sock`), reusing the
ControlMaster connection so additional forwards are cheap. The local interpose
shim then connects to the _local_ forwarded socket exactly as it connects to a
local daemon today — minimal shim change.

> **Consequence — no FD passing.** SCM_RIGHTS / `DuplicateHandle` ancillary data
> does **not** survive a stream forward, and a remote FD is meaningless locally.
> Therefore remote sessions **must** use the FD-less proxy mode (§4.4). This is
> the single largest protocol change and the reason `FsRequest::Read/Write`
> must be wired end-to-end.

Command-exec and FS traffic are separate logical connections (separate forwarded
sockets or separate channels), each multiplexed over the one ControlMaster.

### 4.4 Filesystem forwarding (FD-less proxy mode)

Today the interpose shim calls `FdOpen`, the daemon opens the real file and
returns the **actual FD** over SCM_RIGHTS, and the shim does subsequent
`read`/`write`/`lseek` directly on that FD locally. Remotely, that is impossible.

Remote mode instead:

- The shim, when `AGENTHARBORFS_INTERPOSE_REMOTE=1` (new env flag), issues
  `FsRequest::Open` and receives an opaque **handle id** (`FsHandleResponse`),
  never an FD.
- All subsequent `read`/`pread`/`write`/`pwrite`/`lseek`/`close` are forwarded as
  `FsRequest::Read`/`Write`/`Close` against that handle id; the daemon performs
  the I/O against `FsCore` and returns bytes (`FsDataResponse`) / counts
  (`FsWrittenResponse`).
- Metadata ops (`Stat`, `Lstat`, `Readlink`, directory enumeration, xattrs, etc.)
  already round-trip without FDs and are reused unchanged.
- The shim's mandated invariant ("never silently fall back to real syscalls when
  a daemon socket is configured") is preserved: in remote mode there is _no_
  local AgentHarborFS mount to fall back to, so any unhandled op is an explicit errno.

`FsRequest`/`FsResponse` already exist in `agentharborfs-proto`; the missing piece is
(a) the daemon's interpose loop handling them (it currently handles only the
`FdOpen` path) and (b) the shim emitting them in remote mode.

### 4.5 Command execution forwarding (remote PTY service)

When the command-trace shim intercepts a process launch it rewrites it to
`ah agent record --passthrough ...` as today. In remote mode the passthrough
recorder uses a new `PtySource::Remote` instead of spawning a local PTY:

- The recorder sends a **spawn request** (argv, env, cwd, initial PTY size) to
  the remote daemon's command-exec service over the forwarded channel.
- The remote daemon allocates a PTY using the _same_ `ah-recorder` backend
  (`PtyRecorder`/`portable-pty` on Linux/macOS; ConPTY-or-piped on Windows) and
  launches the child **with both shims injected against the daemon's loopback
  socket**, so the remote child shares the agent's AgentHarborFS view (§4.1).
- The daemon streams `PtyEvent::{Data,Resize,Exit}` back; the local recorder
  feeds them into the existing event loop (the same loop `run_external_pty`
  drives), writing `.ahr` records and broadcasting to the session socket.
  The exit is a `PtyExit` frame (the code) followed by a `PtyExitSignal`
  frame (whether the child died by a signal; the daemon's PTY backend does
  not report which, so its signal number is `0`), after
  which the daemon closes the channel; a recorder that predates the second
  frame stops at `PtyExit` and never reads it
  ([Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 4).
- Local follower input and resize (`inject_rx`, `resize_rx`, `TaskManagerMessage::
{InjectInput,PtyResize}`) are forwarded to the remote PTY.

This is the direct generalization of the macOS sandbox's stdio-mode-3 PTY
forwarding (daemon owns the slave, client owns the master and relays) — except
the master/slave boundary is now a network channel rather than SCM_RIGHTS across
a uid boundary.

### 4.6 Filesystem consistency

The agent's forwarded file ops and any remote command's file ops must observe a
single AgentHarborFS state. We guarantee this by having the remote daemon serve **one**
`FsCore` instance and wiring remote children to it via the daemon's loopback
socket with the interpose shim (remote-local, no network). Branch/snapshot
semantics are the daemon's existing per-session ones; the local agent's
forwarded connection binds to the same session/branch (`BranchBind`).

### 4.7 Recording, followers, replay

Unchanged. The local passthrough recorder still writes the session `.ahr` and
exposes `--session-socket`; `ah show-sandbox-execution` and IDE/ACP followers
attach exactly as in a local session. The only difference is the _source_ of the
`PtyEvent` stream (remote vs. local), which is invisible downstream.

## 5. Protocol Changes

1. **Handshake capability negotiation.** Extend the interpose handshake
   (`HandshakeData`) with a `remote` capability/feature flag so the daemon
   advertises FD-less mode and the command-exec service, and rejects mismatched
   shims with a clear error rather than attempting SCM_RIGHTS.
2. **Wire `FsRequest::Read/Write/Close/Open/...`** through `agentharborfs-daemon`'s
   `handle_client_connection` interpose path (today only the `FdOpen` family is
   handled there).
3. **Command-exec service messages.** A small request/response set carried on the
   command-exec channel: `Spawn{argv,env,cwd,size}` → handle; streamed
   `PtyEvent` frames; `Input{bytes}`, `Resize{cols,rows}`, `Signal`/`Kill`. These
   should reuse `TaskManagerMessage` framing where possible so the recorder code
   barely changes.
4. **Framing unchanged.** SSZ payloads with the existing 4-byte little-endian
   length prefix; works identically over a forwarded stream.

## 6. Platform Matrix

| Aspect                 | Linux server                   | macOS server                                          | Windows server                                                                                    |
| ---------------------- | ------------------------------ | ----------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| FS shim injection      | `LD_PRELOAD`                   | `DYLD_INSERT_LIBRARIES` (SIP caveats on system tools) | Detours DLL inject (`ah-sandbox-interpose-shim`)                                                  |
| Command shim injection | `LD_PRELOAD`                   | `DYLD_INSERT_LIBRARIES`                               | Detours DLL inject                                                                                |
| Remote socket type     | AF_UNIX                        | AF_UNIX                                               | Named pipe (`ah_ipc::to_pipe_name`)                                                               |
| SSH forward            | `StreamLocalForward` (AF_UNIX) | `StreamLocalForward` (AF_UNIX)                        | OpenSSH-for-Windows AF_UNIX forward **or** TCP-on-loopback fallback (named pipe ↔ socket bridge) |
| PTY backend            | `portable-pty` (openpty)       | `portable-pty` (openpty)                              | ConPTY, with piped-stdio fallback (`spawn_piped_backend`) — no resize/stdin per current limits    |
| Default shell          | `bash -lc`                     | `zsh -lc`                                             | `powershell -NoProfile -Command`                                                                  |

Windows is the divergent case on three axes (named pipe vs AF_UNIX, ConPTY/piped
PTY limits, PowerShell quoting). `ah-remote-exec` already has per-OS command
wrapping (`wrap_command_for_os`); the recorder already has the Windows piped
backend. The new risk is forwarding a named pipe over SSH — addressed in the
Windows milestone (§ milestones M6) by bridging the remote named pipe to an
AF_UNIX or loopback-TCP endpoint that OpenSSH-for-Windows can forward.

## 7. Security Model

- **Authentication** is delegated to SSH (`ah-remote-exec::AuthMethod`: key file,
  agent, or password via `sshpass`). We never add a second auth scheme on the
  happy path.
- **No inbound listener** on the remote: the forwarded socket lives in the SSH
  session and is reachable only by the authenticated user.
- **Remote socket authz.** The daemon's remote socket is created mode `0600`
  under a per-session directory owned by the SSH user; on Windows the named pipe
  ACL is restricted to the session user. The daemon validates the peer
  credentials (`SO_PEERCRED` / `getpeereid`) on connect.
- **Binary provenance.** The deployed daemon binary is checksum-verified after
  upload; a future enhancement signs it and pins the checksum in the local
  session record.
- **Teardown.** `RemoteSession::close()` tears down the local forwards and
  ControlMaster, sends `SIGTERM` to the daemon, and removes the per-session
  scratch directory. Dropping an unclosed managed session synchronously tears
  down its local SSH resources; because `Drop` cannot send the asynchronous
  remote signal, the daemon's mandatory finite idle timeout is the cleanup
  backstop. The daemon then reaps command children and recursively removes its
  sockets, deployed binary, logs, and scratch directory.
- **Managed timeout policy.** Omitting `RemoteSessionConfig::idle_timeout_secs`
  resolves to 3600 seconds. Explicit managed values must be 1 through 604800
  seconds (seven days); zero and larger values are rejected before SSH or remote
  filesystem side effects. Active FS or command-exec connections pause the idle
  clock, so the policy bounds abandoned sessions without limiting active ones.
  Direct standalone `ah-remote-session-daemon` operators may omit
  `--idle-timeout` or pass `0` only when an external supervisor owns teardown.
- **Session hold.** A session is active while its owner holds it, not only
  while a command or FS operation is in flight: an agent that is still starting,
  or that thinks for minutes before its first routed command, has no connection
  of its own. `RemoteSession::open` therefore takes a **session hold** — one FS
  connection through the forwarded socket that completes the FD-less remote
  handshake and then sends nothing — before it returns, and keeps it until
  `close()`, drop, or `release_hold()`. The idle clock thus measures the time
  since the owner went away (closed, dropped, crashed, or lost its transport,
  each of which closes the hold), never the time since the last command. A hold
  that cannot be established means the FS forward does not reach the daemon, so
  `open` tears the session down and fails. `ensure_connected()` treats a missing
  or broken hold as unhealthy: over a healthy transport it re-takes the hold on
  the existing forwards (so connections in flight through them survive), and
  otherwise it re-takes it after re-opening the forwards. The hold's handshake
  reports a reserved process id that no kernel assigns, not the local pid: the
  overlay backend keys its per-process state by handshake pid, and those pids
  name remote processes, which a local pid could collide with. An owner that
  hands the session to processes it does not track (the detached
  `ah task --remote` launcher, §9) calls `release_hold()` first, so the idle
  timeout still bounds the remote side; until agent-exit supervision owns that
  session, a detached agent with no FS or command traffic for the whole timeout
  loses its daemon. The hold is taken on Unix clients only; on a Windows client,
  whose forward is not yet reachable from `std` (M6), it is a no-op.
- **Forward lifetime.** The local end of each forward is a listener inside
  the session's SSH ControlMaster: the `ssh -N -L` client that requests it
  over the control socket hands it to the master and exits. A master with
  `ControlPersist` exits once that long has passed with no channel open, and
  its listeners go with it while their socket files remain, so a client then
  gets `ECONNREFUSED` from a session whose daemon is still running.
  `RemoteSession::open` therefore starts the ControlMaster with a
  `ControlPersist` no shorter than the managed idle timeout (a configured
  longer value, or OpenSSH's indefinite `0`, is kept). Every connection
  through a forward is a channel of the master, so the master's countdown and
  the daemon's idle clock run over the same gaps: the forwards accept for as
  long as the daemon may still serve them, and an abandoned master still
  exits. The cost is that the master of an owner that crashed without
  `close()` lingers, like its daemon, for up to the idle timeout.

## 8. Performance

Per-syscall FS forwarding over SSH is the dominant cost; a build that stats
thousands of files will round-trip each. Mitigations, in priority order:

1. **ControlMaster multiplexing** (already in `ah-remote-exec`) avoids
   per-channel handshakes.
2. **Run command file I/O remote-local.** Because remote children interpose to
   the daemon's loopback socket (§4.1), the bulk of I/O (compilers, test runners)
   never crosses the network — only the _agent's own_ reads/writes do.
3. **Batch/readahead (follow-up).** Metadata prefetch on directory enumeration
   and write coalescing are deferred to the performance milestone.
4. **Optional local metadata cache (future).** Out of v1 scope (§11).

A measured latency budget and a benchmark (small-file build under remote mode vs.
local AgentHarborFS) is part of the hardening milestone.

## 9. Failure Modes and Lifecycle

- **SSH drop mid-session:** the forwarded sockets close; in-flight FS ops fail
  with `EIO`. Transport loss does not signal the detached remote daemon to exit.
  `RemoteSession::ensure_connected()` performs bounded reconnect using
  `ah-remote-exec` retry/backoff while the daemon remains alive; if the session
  is abandoned, closing the forwarded connections (the session hold among
  them, §7) lets the mandatory managed idle timeout expire and trigger daemon
  cleanup.
- **Daemon crash on remote:** detected via channel EOF; same handling as SSH
  drop. An external reaper may remove crash residue on the next connection; the
  daemon cannot run its own teardown after an unhandled process crash.
- **Orphaned remote children:** the daemon tracks spawned PIDs and kills them on
  connection teardown and shutdown. Signal, explicit-close, and idle-timeout
  shutdown paths sweep the complete session scratch directory.
- **Detached `ah task --remote` local transport:** the task launcher currently
  transfers the ControlMaster, which holds both forwards' listeners (§7
  "Forward lifetime"), out of Rust ownership so the multiplexer-hosted agent
  can outlive the command that created it. The master exits after the same
  no-connection period that idles the daemon out, but nothing ties it to the
  agent's exit. Agent-exit supervision for this intentionally detached local
  transport remains required; transport loss or remote idle cleanup must not be
  documented as providing it.
- **Stale deploy:** checksum mismatch triggers re-upload.

## 10. Testing Strategy

This follows `docs/contributors/Designing-Automated-Tests.md`: land tests at the
**lowest meaningful layer**, then prove the same behavior at a **higher layer**,
and keep everything **deterministic** by mocking _only_ the LLM (via the LLM API
Proxy / `mock-agent`) — the SSH server, daemon, shims, and agents all run for
real.

**Why the matrix must use real agents.** Per §4.1/§8, a command's file I/O runs
_remote-local_ (no network) while the **agent's own** file I/O is the path that
crosses the SSH link. Only a real agent exercises the agent-side I/O path, so the
top-layer matrix is driven by **real agents replaying scenario files**, not by
command-only fixtures.

### Layer 1 — unit / lowest-layer (deterministic, no SSH)

- **Transport forward helper** (`ah-remote-exec` / `ah-ssh-bridge`): drive the new
  `StreamLocalForward` setup through the existing `MockRemoteExecutor` /
  `MockSshBridge`; assert the emitted `ssh` argv, forward lifecycle, and teardown
  with no real connection.
- **Protocol** (`agentharborfs-proto`): SSZ encode/decode round-trips for the `remote`
  handshake capability and the command-exec message set.
- **FD-less FS handlers** (`agentharborfs-daemon`): unit-test `FsRequest::{Open,Read,
Write,Close,...}` against an in-memory `FsCore` — no shim, no network.
- **`PtySource::Remote` loop** (`ah-recorder`): drive `run_remote_pty` from an
  in-memory mock command-exec channel emitting `PtyEvent`s; assert `.ahr` records,
  session-socket bytes, and `inject_rx`/`resize_rx` forwarding. Mirrors the
  existing passthrough tests with a fake remote source.

### Layer 2 — crate-integration (real shim + real daemon)

- **FD-less FS parity, no SSH** (`agentharborfs-e2e-tests`): start a real
  `agentharborfs-daemon`, inject the shim with `AGENTHARBORFS_INTERPOSE_REMOTE=1` against a
  _local_ Unix socket, and assert byte-identical results vs. the existing
  FD-passing local mode. Pins the FD-less path without network noise (reuse
  `start_daemon_with_mode` + `execute_test_scenario`).
- **Loopback-remote e2e** (new `tests/e2e-tests/remote-ssh-e2e/`): the real
  `RemoteSession` orchestrator deploys the daemon to a temp dir, opens a
  `StreamLocalForward` over **real `ssh localhost`**, and drives a command through
  the remote command-exec service; assert `.ahr` byte-parity against the local
  passthrough run (reuse the `StreamFanout`/`Follower` helpers and
  `TaskManagerMessage::PtyData` parsing from `ah-command-trace-e2e-tests`).
  **Requires the local-sshd fixture below.**

### Prerequisite — local sshd fixture (new)

No test currently stands up a local `sshd`; existing real-SSH tests assume an
external server gated by `AH_SSH_TESTS=1`. We add a reusable fixture that spawns a
throwaway `sshd` on a dynamic port, generates an ephemeral keypair into a temp
dir, writes `authorized_keys`, and yields a `RemoteHost` pointed at it. This is
the foundation for every loopback test and for Test A.

### Layer 3 — real-agent matrix over local SSH (Test A)

Extend the agent matrix in `tests/e2e-tests/acp-client-runs-scenario/` with a new
execution-location dimension `RemoteMode { Local, SshLocalhost }` (per the doc's
"Extending a Matrix Test" guidance — a small enum + `#[case]`/rstest cell). For
each agent (claude, codex, opencode, goose, gemini, aider, cline, continue, …),
replay one canonical scenario that **edits files and launches commands** against
the local sshd fixture, mocking only the LLM via the LLM API Proxy. Assert: final
filesystem state and `.ahr` recording match the local-mode cell; the agent
connected to the remote daemon; command-launched file effects occurred remote-side
(not over the network). Gate impossible cells with `#[ignore]`, never the failing
ones.

### Layer 4 — cross-OS VM matrix (Test B)

A new VM-backed suite (`tests/e2e-tests/remote-ssh-vm-e2e/`, sibling to
`fleet-vm-e2e/`) uses the multi-OS harness `crates/ah-harness-vm` —
`VMInstance` (Ubuntu), `darwin::DarwinVMInstance` (macOS),
`windows::WindowsVMInstance` (Windows), whose images already provision an SSH
server with keys/credentials. With each guest OS as the SSH **server**, run one
canonical remote session (deploy daemon → forward → scenario with edits +
commands) and assert recording/filesystem parity. Gated like the other VM suites
(CI/nightly, env-var/label; runs under the `just test-in-vm`-style infrastructure,
never the host full-suite).

### Parity oracle

The local-mode session is the oracle for every remote test: for a fixed scenario,
the remote `.ahr` byte stream, session-socket output, exit codes, and final FS
state must equal the local-mode run (modulo timing), reusing the existing
passthrough-parity assertion helpers.

## 11. Open Questions / Future Work

- **Enrollment/QUIC integration.** Reaching enrolled executors through the
  server's HTTP CONNECT tunnel (`Executor-Enrollment`) instead of ad-hoc SSH,
  so the same remote-session machinery works for managed fleets.
- **Local metadata/content caching** to cut per-syscall latency for the agent's
  own reads.
- **Partial/hybrid forwarding** (some paths served locally, some remotely) for
  mixed workspaces.
- **Reconnect/resume** of a remote session after transient disconnect without
  losing recorder state.
- **Cross-machine branch sharing** (`AgentHarborFS/Cross-Machine-Branch-Sharing.md`) as
  an alternative file-distribution model.

## 12. Building-Block Reference

| Building block                 | Crate / file                                                                                 | Key types                                                                                                                            |
| ------------------------------ | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| SSH exec + auth + multiplexing | `ah-remote-exec` (`src/executor.rs`, `src/ssh.rs`, `src/control_master.rs`, `src/config.rs`) | `RemoteExecutor`, `SshRemoteExecutor`, `ExecOptions`, `RemoteHost`, `AuthMethod`, `ControlMaster`                                    |
| Pluggable SSH bridge / tunnels | `ah-ssh-bridge` (`src/lib.rs`, `src/real_ssh.rs`)                                            | `SshBridge`, `SshSession::open_tunnel`, `RealSshBridge`                                                                              |
| Binary deploy over SSH         | `ah-remote-exec::copy_to`; `ah-vm-provision` step pattern                                    | `RemoteExecutor::copy_to`                                                                                                            |
| FS interpose protocol          | `agentharborfs-proto` (`src/messages.rs`)                                                    | `Request`/`Response`, `FdOpenRequest`, **`FsRequest`/`FsResponse`** (`FsReadRequest` ~1905, `FsWriteRequest` ~1913), `HandshakeData` |
| FS daemon                      | `agentharborfs-daemon` (`src/daemon.rs`, `bin/agentharborfs-daemon.rs`)                      | `AgentHarborFsDaemon`, `handle_client_connection`, `ConnectionStream`                                                                |
| FS shim                        | `agentharborfs-interpose-shim` (`src/unix/mod.rs`, `src/windows/`)                           | `attempt_handshake`, `send_fd_response`; new `AGENTHARBORFS_INTERPOSE_REMOTE` mode                                                   |
| Command interception           | `ah-command-trace-shim` (`src/passthrough.rs`, `src/posix.rs`)                               | `PassthroughConfig::rewrite`                                                                                                         |
| PTY spawn + stream             | `ah-recorder` (`src/pty.rs`, `src/passthrough_recorder.rs`)                                  | `PtyRecorder`, `PtyEvent`, `PassthroughRecorder`, `PtySource::{Spawned,External}`, `from_pty_master`, `run_external_pty`             |
| Follower / relay / recording   | `ah-core` (`src/task_manager_wire.rs`), `ah-recorder` writer                                 | `TaskManagerMessage::{PtyData,PtyResize,PtyExit,InjectInput}`                                                                        |
| macOS PTY-forwarding precedent | `ah-fs-snapshots-daemon` (`src/server.rs` stdio-mode-3)                                      | PTY slave via SCM_RIGHTS + `TaskManagerMessage` relay                                                                                |

See `SSH-Remote-Sessions.milestones.org` for the implementation plan.
