<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Dev-VM Sessions — Host-daemon-driven agents inside a sandboxed VM
status: Historical — M4–M6 SSH-tunnel + cred-mount transport DELETED in LR4 (2026-06-11)
last_updated: 2026-06-11

---

> **Status banner (2026-06-11).** **The M4–M6 SSH-`-R` tunnel + Tart
> `--dir` cred-mount transport described below has been DELETED from
> the code base as the final deliverable of the LR track
> ([Legacy-Retirement-Integration.plan.org §LR4](../milestones/Legacy-Retirement-Integration.plan.org)).**
> The retired files were:
>
> - `crates/ah-cli/src/agent/legacy_in_vm_tunnel.rs` (renamed from
>   `in_vm_tunnel.rs` in LR2, deleted in LR4)
> - `crates/ah-cli/scripts/ah-vm-cred-bootstrap`
> - `crates/ah-cli/src/agent/cred_mounts.rs` plus the four legacy
>   test files (`agent_start_vm_smoke.rs`,
>   `agent_start_vm_host_daemon.rs`,
>   `agent_start_vm_dogfood_dry_run.rs`, `agent_cred_mounts.rs`)
>
> The `--legacy-vm-transport` CLI escape hatch was also removed. The
> regression test `crates/ah-cli/tests/legacy_files_removed.rs`
> asserts via `std::fs::exists` that the retired files stay gone.
>
> The M1–M7 milestones remain in this document as historical record
> only; the live transport is the single hardened path:
> per-VM bootstrap payload (see
> [Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md)),
> first-boot enrollment to obtain an X.509 SVID (see
> [Executor-Enrollment.md §3.7](Executor-Enrollment.md#37-ephemeral-cloud-vm-enrollment-one-shot-bootstrap-token)),
> and a long-lived QUIC connection that carries both recording
> push and pull-RPC traffic (see
> [REST-Service/API.md §"The enrollment channel"](REST-Service/API.md#the-enrollment-channel-server--executor)).
> The single path applies to every executor — cloud VMs _and_
> local Tart/Lima/QEMU VMs spawned by a developer's own daemon.
>
> New work MUST NOT revive the retired transport; see the campaign
> breakdown in
> [REST-Service/API.md §"Credential bootstrap"](REST-Service/API.md#credential-bootstrap-for-cloud-vm-images)
> for the replacement architecture (CB / BI / QC / LS / LR tracks).

## Summary

Evolves the existing `ah agent start --sandbox --sandbox-type vm` flow
([CLI.md §VM Sandbox](CLI.md)) from "bootstrap `ah webui` inside the VM

- poll for output" to a **host-daemon-driven** model: the per-user AH
  daemon stays on the host (per
  [Auto-Daemonization.md](Auto-Daemonization.md)), the VM-side agent
  process reports recording events back via the existing AHR streaming
  protocol (POST `/api/v1/sessions/{id}/recording/append`), and
  credential setup reuses the `ah-agents` per-session HOME mechanism
  ([`crates/ah-agents/src/credentials.rs`](../crates/ah-agents/src/credentials.rs))
  against host paths mounted into the VM.

The user-facing CLI does not change. What changes is the implementation
of `crates/ah-cli/src/agent/start.rs::run_vm_task`, which today
([line 4448](../crates/ah-cli/src/agent/start.rs)) does:

1. Bootstrap `ah webui` in the VM
2. POST a task to the VM's REST API
3. Poll the VM for output

The new flow does:

1. Ensure the host daemon is up (auto-spawn per Auto-Daemonization)
2. Reverse-SSH-tunnel the daemon's REST port into the VM
3. Run the agent process directly in the VM (no in-VM webui) with
   `AH_DAEMON_URL` pointing at the tunneled loopback
4. Agent's recorders (PTY, LLM proxy, command-trace shim,
   session-file watcher) stream AHR records back to the host daemon
   via the streaming protocol
5. The host daemon writes them to
   `~/Library/Caches/agent-harbor/sessions/<id>/events.ahr` —
   `ah session view <id>` on the host then works identically to a
   local run

## Why this is the right model

The Auto-Daemonization spec [§AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream)
already defines the protocol shape we need:

> _"Daemon behavior when remote-server is configured: As
> `TaskManagerMessage::SessionEvent` / `PtyData` / `PtyResize` records
> arrive on `task_manager_sock`, the daemon writes them locally (to
> its own `recordings_dir/{session_id}/events.ahr`) and appends them
> to an in-memory upstream buffer. A background uploader flushes the
> buffer to the remote server every N records or T milliseconds
> (whichever first), using exponential-backoff retry on network
> errors."_

For Dev-VM sessions, **the VM is the executor producing events** and
**the host daemon is the coordinator**. This is the same pattern as
the multi-OS-testing executor-enrollment, just with the VM physically
on the same machine.

Three benefits:

1. **No daemon in the VM.** Today the in-VM `ah webui` is a transient
   ~120 MB resident-set process per VM. With the host daemon
   serving all VMs in parallel, the VM image stays small.
2. **One source of truth for liveness, recordings, REST.** The host
   tray icon, WebUI, and `ah session view` all see the VM's session
   the moment events start flowing. Today the host has to reach into
   the VM via SSH to discover anything.
3. **Credential boundary stays clean.** Credentials are owned by the
   host daemon; the VM gets per-session HOMEs mounted in via Tart
   `--dir`/libvirt-9p/Hyper-V SMB. The VM never gets the raw store.

## Architecture

```
┌──────────────────────────────────────────────────────────────────────┐
│  HOST                                                               │
│                                                                      │
│  ┌─────────────────────────────────────┐                            │
│  │  ah server (per-user, auto-spawned) │  ← Auto-Daemonization.md   │
│  │  REST/SSE on 127.0.0.1:DAEMON_PORT  │                             │
│  │  + recordings_dir aggregator        │                             │
│  └────────▲────────────────────────────┘                            │
│           │                                                          │
│           │ REST/WS over SSH-R tunnel                                │
│  ─────────┼──────────────────────────────────────────────────────── │
│  GUEST    │                                                          │
│           │                                                          │
│  ┌────────┴────────────────────────────┐                            │
│  │  ah agent start [args]              │  foregrounded over SSH;    │
│  │   (in-VM `ah` from base image)      │  inherits AH_DAEMON_URL    │
│  │                                     │                             │
│  │  ┌─ session HOME (ah-agents) ─────┐ │  populated by              │
│  │  │  ~/.config/ah-session-<id>/    │ │  ah-agents::credentials::  │
│  │  │   .codex/auth.json    (symlink)│ │   symlink_files() against  │
│  │  │   .claude/.credentials(symlink)│ │  host-mounted source paths │
│  │  │   .gemini/oauth_creds (symlink)│ │  (see mount manifest below)│
│  │  │   …                            │ │                             │
│  │  └────────────────────────────────┘ │                             │
│  │                                     │                             │
│  │  PTY recorder ─┐                    │                             │
│  │  LLM proxy    ─┼─→ AHR records (SSZ frames) →                    │
│  │  Cmd-trace shim─┤   POST /api/v1/sessions/<id>/recording/append   │
│  │  Session watcher ┘                  │                             │
│  └─────────────────────────────────────┘                            │
└──────────────────────────────────────────────────────────────────────┘
```

## Credential propagation: ah-agents per-session HOME over mounts

`ah-agents` already provides per-session credential isolation:

- `copy_files(files, src_base, dst_base)` — used on macOS/Windows
  where symlink semantics across the home-keychain boundary are
  fragile.
- `symlink_files(files, src_base, dst_base)` — used on Linux so
  token refreshes by the agent (OAuth rotations, refresh-token
  replacements) flow back to the source HOME and are picked up by
  subsequent sessions.

For Dev-VM sessions, the source-HOME is reachable from inside the VM
via the hypervisor's shared-folder primitive (Tart `--dir`,
libvirt `<filesystem>`, Hyper-V SMB share). The session HOME is created
inside the VM at the standard ah-agents path; `symlink_files()`
(Linux/Tart-macOS where symlinks across mount boundaries work) or
`copy_files()` (Hyper-V/Windows) points it at the mount.

### Mount manifest (added at VM-start time)

`run_vm_task` adds the following mounts to the orchestrator's
`VmCreateOptions::mounts` (extending `ah_vm::VmMount` to support
read-write):

| Host path                            | Guest mount name | Mode | Why                                                                                                                               |
| ------------------------------------ | ---------------- | ---- | --------------------------------------------------------------------------------------------------------------------------------- |
| `~/.config/agent-harbor`             | `ah-config`      | rw   | AH credentials store + accounts.toml (per Credentials-Management). RW so `last_used`/`status` updates from VM activity flow back. |
| `~/.config/agent-harbor/agent-homes` | `agent-homes`    | rw   | Pre-existing AH-managed per-agent homes ([Credentials-Management M5][credentials-m5]).                                            |
| `~/.codex`                           | `codex-home`     | rw   | Codex CLI per-user state; tokens refresh requires write.                                                                          |
| `~/.claude`                          | `claude-home`    | rw   | Claude Code per-user state; OAuth tokens refresh.                                                                                 |
| `~/.config/gemini-cli`               | `gemini-config`  | rw   | Google OAuth tokens refresh.                                                                                                      |
| `~/.config/github-copilot`           | `copilot-config` | ro   | hosts.json — read-only; refresh handled via separate device-code flow.                                                            |

[credentials-m5]: ../docs/archive/milestone-status/Credentials-Management.md

The mount paths inside the VM are orchestrator-specific (Tart:
`/Volumes/My Shared Files/<name>`; libvirt: `/mnt/<name>`;
Hyper-V: `\\tsclient\<name>`). The VM-side bootstrap shipped with the
AH base image (`/usr/local/libexec/ah/ah-vm-cred-bootstrap`)
normalizes them to the standard ah-agents source paths
(`/Users/admin/.codex/`, etc.) before the agent launches.

### Why not just inject env vars?

Pure env-var injection (`OPENAI_API_KEY=… ah agent start …`) works for
agents that read API keys from env, but fails for OAuth-based agents
(Claude Code, Codex, Gemini) that look up `~/.codex/auth.json` etc.
The HOME-mounting approach unifies both: env-based agents see env
(set from a sourced `~/.config/agent-harbor/api-keys.env`),
HOME-based agents see their dotfiles, and ah-agents handles both with
its existing per-session HOME pipeline.

## AHR streaming: VM agent → host daemon

The streaming-upstream protocol is defined in
[Auto-Daemonization.md §AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream):

- `POST /api/v1/sessions/{id}/recording/append` — length-prefixed SSZ
  frames matching the on-disk AHR block format (see
  [ah-agent-record.md](ah-agent-record.md)).
- `POST /api/v1/sessions/{id}/recording/finalize` — mark complete.
- Or the bidirectional WebSocket `WS /api/v1/sessions/{id}/recording`
  (preferred for high-throughput SSE-friendly clients; same framing).

For Dev-VM sessions, the VM agent uses this exact path. The transport
is HTTP over an SSH `-R` reverse tunnel that maps
`host:127.0.0.1:DAEMON_PORT` to `localhost:DAEMON_PORT` inside the VM.
The agent's `AH_DAEMON_URL` env var tells the in-VM `ah` binary where
to report:

```sh
# inside ssh -R … admin@vm
AH_DAEMON_URL=http://127.0.0.1:${DAEMON_PORT}  ah agent start [args]
```

From the agent's perspective this is "local mode against a daemon at
this URL" — same code path it uses to talk to its own on-host daemon,
just over the loopback the SSH `-R` tunnel maps to the host.

## Implementation changes (concrete diff vs. today)

### `crates/ah-cli/src/agent/start.rs::run_vm_task`

Currently bootstraps `ah webui` in the VM + POSTs a task. The new
version (sketched):

```rust
async fn run_vm_task(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &ah_vm::VmId,
    config: &AgentLaunchConfig,
    agent_software: AgentSoftware,
    args: &AgentStartArgs,
) -> anyhow::Result<()> {
    // 1. Ensure host daemon is up + get its REST port.
    let daemon_port = ah_daemon::ensure_running().await?;

    // 2. Set up SSH reverse tunnel for the daemon port.
    let tunnel = ssh_reverse_tunnel(vm_id, daemon_port).await?;

    // 3. Set up credential mounts (idempotent if VM already has them).
    ensure_credential_mounts(orchestrator, vm_id).await?;

    // 4. Run agent in VM with AH_DAEMON_URL set; foreground over SSH.
    let exit = ssh_run_foreground(
        vm_id,
        &format!("AH_DAEMON_URL=http://127.0.0.1:{daemon_port} ah agent start {args}"),
        tunnel.handle(),
    ).await?;

    drop(tunnel);
    exit.into_result()
}
```

The old `bootstrap_vm_access_point` + `create_task_via_rest_url` +
`stream_task_output_url` path is removed.

### `crates/ah-vm/src/backends/` — add Tart orchestrator

Tart is missing from the current `--vm-orchestrator` set (the spec
mentions auto/lima/qemu/hyperv/virtualbox; CLI today only resolves
lima). For macOS Dev-VM Sessions to work we need
`crates/ah-vm/src/backends/tart.rs` exporting a `TartOrchestrator`
that implements `VmOrchestrator`. The vm-harness library
(`metacraft-labs/vm-harness/src/vm_harness/backends/tart.nim`)
already implements every primitive we need; the Rust port is a
straight translation of that to the `VmOrchestrator` trait.

### `crates/ah-daemon` (new crate? or absorbed into ah-cli)

`ah_daemon::ensure_running()` and `ah_daemon::current_port()`
helpers. These live wherever the unified-daemon implementation lands
per Auto-Daemonization (today the implementation is partial — the
`ah acp --daemonize=auto` lifecycle from
[`crates/ah-cli/src/acp.rs:1148–1249`](../crates/ah-cli/src/acp.rs)
is the reference). At minimum we need a `current_port()` accessor
that reads the daemon's PID file + port file.

### `/usr/local/libexec/ah/ah-vm-cred-bootstrap` (in base image)

A small shell script shipped in the AH base image (per
[metacraft/ah-vm-image-templates/docs/layered-image-architecture.md](https://github.com/agent-harbor/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md))
that runs at first SSH-in and symlinks the orchestrator-specific
mount paths to the standard ah-agents source paths.

## Path forward (implementation order)

1. **Add Tart to `VmOrchestrator`**
   ([`crates/ah-vm/src/backends/tart.rs`](../crates/ah-vm/src/backends/tart.rs))
   — translate vm-harness's Tart backend. Unlocks `--vm-orchestrator tart`
   (auto-detect on macOS).
2. **Daemon port discovery primitive** —
   `ah_daemon::current_port()` reading the daemon's PID/port file (or
   spawning the daemon if absent per Auto-Daemonization's lazy-start
   rules).
3. **AHR streaming endpoints** in `ah-rest-server`
   (`POST /api/v1/sessions/{id}/recording/{append,finalize}` per
   [Auto-Daemonization.md](Auto-Daemonization.md)). Without these the
   VM has nowhere to send records.
4. **Rewrite `run_vm_task`** to the host-daemon model (SSH `-R` tunnel
   - AH_DAEMON_URL + direct agent invocation). Remove the
     bootstrap-webui-in-VM path.
5. **Mount manifest + bootstrap script** —
   `ensure_credential_mounts` in `run_vm_task` + the in-VM
   `ah-vm-cred-bootstrap` shipped in the base image.
6. <a id="m6--smoke-test"></a>**Smoke test** —
   `ah agent start --sandbox --sandbox-type vm --vm-orchestrator tart
--vm-name ah-test-runner-macos --agent claude-code --prompt
"echo hello > /tmp/hello"`. Verify the AHR file appears at
   `~/Library/Caches/agent-harbor/sessions/<id>/events.ahr` on the
   host with PTY + LLM + cmd-trace + session-file events.
7. **Dogfood scenario**: same flow but prompt = "fix the Interpose
   `mode_t` reading bug in `crates/agentharborfs-interpose-shim` on
   darwin-aarch64; run the targeted nextest until green". The success
   criterion is the same nextest invocation passing inside the VM
   (the host operator sees everything via `ah session view`).

## What this replaces in CLI.md

[CLI.md §VM Sandbox](CLI.md#vm-sandbox-sandbox-type-vm) currently
documents the "bootstrap `ah webui` in VM + poll" flow. Once steps 1–6
above ship, that section should be updated to describe the
host-daemon model. The user-facing flags don't change.

## See also

- [Auto-Daemonization.md](Auto-Daemonization.md) — the per-user daemon
  lifecycle and AHR streaming protocol this spec builds on.
- [Credentials-Management.status.md](../docs/archive/milestone-status/Credentials-Management.md)
  — host-side credential store + per-agent native homes that the
  mount manifest exposes to the VM.
- [AHR-Event-Fusion.md](AHR-Event-Fusion.md) — the recording-event
  observer model whose output the daemon collects.
- [CLI.md §VM Sandbox](CLI.md) — current user-facing flag set
  (preserved by this spec).
- [`ah-lib/skills/Onboard-Project-VM.md`](../ah-lib/skills/Onboard-Project-VM.md)
  — how the underlying VM is provisioned (project-agnostic skill).
- [`metacraft/ah-vm-image-templates/docs/layered-image-architecture.md`](https://github.com/agent-harbor/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md)
  — what the AH base image must ship for this flow to work (Layer 2:
  `.app` + FSKit + dev-mode + agentic-tools + ah-vm-cred-bootstrap).
