<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Dev-VM-Sessions — Manual smoke procedure
status: Draft, Needs-Operator-Run
last_updated: 2026-06-10

---

## Purpose

This document is the operator-facing recipe for the **manual** half of
[Dev-VM-Sessions.md M6 — Smoke test](Dev-VM-Sessions.md#m6--smoke-test).
The in-process / stub-orchestrator smoke (M2 ⇒ M5 call chain, mount
manifest wiring, SSH argv shape) is covered by automated tests in
`crates/ah-cli/tests/agent_start_vm_smoke.rs`. The portion that
**cannot** run in CI today — a real Tart VM, real API credentials, real
agent invocation, real AHR records landing on the host — is documented
here so a human operator can verify it on demand once the prerequisites
are in place.

The high-level claim under test:

> `ah agent start --sandbox --sandbox-type vm` runs the agent inside a
> Tart VM, with credentials projected in via M5 mounts, while the
> host-side AH daemon receives every recording event over a reverse
> SSH tunnel and persists them to `~/Library/Caches/agent-harbor/`
> exactly the way a local (non-VM) session does.

## Prerequisites

External dependencies that the test operator must satisfy **before**
following this procedure:

1. **Tart base image provisioned via `prepare.sh` Stages 1+2.** The base
   image must include the AH layered-image bake described in
   [ah-vm-image-templates §Layered architecture](https://github.com/agent-harbor/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md):
   the `.app` bundle, FSKit extension, agentic CLIs (`claude`, `codex`,
   `gemini`, …), and the `/usr/local/libexec/ah/ah-vm-cred-bootstrap`
   script. If the base image predates the script bake, the M5 runner
   scp's a per-session copy to `/tmp/ah-vm-cred-bootstrap` automatically.

2. **FSKit extension in dev-mode.** macOS gates loading unsigned FSKit
   extensions behind `csrutil` + a reboot. The mechanism, the failure
   modes, and the recovery procedure are documented in
   [ah-vm-image-templates/docs/layered-image-architecture.md §FSKit
   dev-mode](https://github.com/agent-harbor/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md).
   This is the principal external blocker for the smoke; **the in-code
   smoke does not require it**.

3. **Host has API credentials at the standard ah-agents paths.** At a
   minimum one of:
   - `~/.codex/auth.json` — Codex CLI per-user OAuth token.
   - `~/.claude/.credentials.json` — Claude Code per-user OAuth token.
   - `~/.config/gemini-cli/oauth_creds.json` — Gemini OAuth token.
   - `~/.config/agent-harbor/accounts.toml` — AH account selection.

   Paths that do not exist are silently skipped by the M5 manifest
   (`ensure_credential_mounts` logs them at WARN); a smoke run with
   zero credentials present is still a valid functional run but
   exercises only the no-auth `--prompt` path.

4. **A registered Tart VM named `ah-test-runner-macos`** with SSH
   enabled on port 22 of its NAT'd IP, the `ah` binary in
   `/usr/local/bin`, and `bash` reachable via the login PATH. The
   layered base image provides these.

## Step 1 — Start (or auto-spawn) the host daemon

The runner auto-spawns the daemon on first call to `current_port()`
(M2). If you want to pre-start it explicitly, or to observe its log on
a separate terminal:

```sh
ah daemon ensure                          # idempotent — exits 0 if up
ah daemon status                          # confirms PID + REST port
tail -F ~/Library/Logs/agent-harbor/ah-daemon.log
```

The PID file lands at `~/Library/Application Support/agent-harbor/daemon.pid`
and includes the daemon's REST port (the value the M4 runner threads
into `AH_DAEMON_URL`).

## Step 2 — Run the agent inside the VM

```sh
ah agent start \
  --sandbox --sandbox-type vm \
  --vm-orchestrator tart \
  --vm-name ah-test-runner-macos \
  --agent claude-code \
  --prompt "create a file at /tmp/hello.txt with the content 'hi from VM'"
```

Internally this executes the M2 → M3 → M4 → M5 → M6 chain end-to-end:

1. **M2** — `ah_daemon::current_port()` discovers (or spawns) the host
   daemon and returns its REST port.
2. **M6 wiring (`run_in_vm` in `crates/ah-cli/src/agent/start.rs`)** —
   the M5 standard manifest is resolved against the host `$HOME`,
   filtered to present-on-host entries, and threaded into
   `VmCreateOptions::mounts` (temporary VM) **or** a single WARN line
   is emitted listing the entries that should have been wired
   (existing named VM — Tart doesn't support hot-mount, so we don't
   block the run).
3. **M4 — Reverse tunnel.** An `ssh -R <port>:127.0.0.1:<port>`
   foregrounded process opens the host daemon's REST URL inside the
   VM at `http://127.0.0.1:<port>` (the value the M4 runner exports
   as `AH_DAEMON_URL`).
4. **M5 — Bootstrap upload.** The embedded `ah-vm-cred-bootstrap`
   shell script is `scp`'d into `/tmp/ah-vm-cred-bootstrap`. It runs
   on the VM under `bash -lc` and symlinks
   `/Volumes/My Shared Files/<mount-name>` → `$HOME/<canonical-path>`
   for each present-on-host row.
5. **M4 — Agent invocation.** The composed remote shell command is
   `chmod +x /tmp/ah-vm-cred-bootstrap && /tmp/ah-vm-cred-bootstrap
 && AH_DAEMON_URL=http://127.0.0.1:<port> exec ah agent start --agent
 claude-code --prompt 'create a file at /tmp/hello.txt …'`. The
   in-VM `ah` reads the standard ah-agents per-session HOME from the
   mounted source paths the bootstrap script symlinked into place.

## Step 3 — Watch the foregrounded agent

The operator's terminal inherits the agent's stdio over SSH. Expected
output:

- A line announcing the AH daemon endpoint
  (`session id <uuid> registered with daemon at http://127.0.0.1:<port>`).
- The agent's own PTY surface — for `claude-code`, the TUI dashboard.
- Tool-call / file-edit lines as the agent does its work.
- A `session finalized` line on clean exit.

The runner returns control to the calling shell when the agent process
exits.

## Step 4 — Verify the AHR file appears on the host

```sh
ls -1 ~/Library/Caches/agent-harbor/sessions/ | tail -1
SESSION_DIR="$HOME/Library/Caches/agent-harbor/sessions/$(ls -1 ~/Library/Caches/agent-harbor/sessions/ | tail -1)"
ls -la "$SESSION_DIR"
test -s "$SESSION_DIR/events.ahr"   && echo "events.ahr present and non-empty"
```

Required artifacts in `$SESSION_DIR/`:

- `events.ahr` — non-empty SSZ-framed AHR file. The streaming append
  endpoint (M3) is what writes this; if it's empty, the reverse tunnel
  or the daemon's `recordings_index` row is misconfigured.
- `metadata.json` — session metadata recorded by the daemon at
  registration time.

Optionally, decode the AHR header to confirm the record kinds:

```sh
ah session inspect --raw "$SESSION_DIR/events.ahr" | head -20
```

Expected record kinds across the run:

- `PtyData` / `PtyResize` — the agent's terminal stream.
- `AgentEvent` — high-level lifecycle events from the agent (M3-streamed,
  with the HWM filter ensuring no duplicates if SSH reconnects).
- `LlmRound` — from the LLM proxy recorder.
- `CommandTrace` — from the cmd-trace shim.
- `SessionFile` — from the session-file watcher (the file the agent
  creates in Step 6).

## Step 5 — Open the TUI dashboard

```sh
ah session view "$(basename "$SESSION_DIR")"
```

Required panels populated:

- **PTY view** — replay of the agent's terminal.
- **LLM proxy view** — request/response rounds.
- **Cmd-trace view** — exec'd commands.
- **Files view** — the `/tmp/hello.txt` write recorded as a
  `SessionFile` event.

If any panel is empty but the AHR file has the corresponding record
kind, the bug is in the dashboard's decoder; if the AHR file lacks
those record kinds, the bug is in either the VM-side recorder
(`ah agent start` failed to enable that observer) or in the M3 server
filter dropping them.

## Step 6 — Verify side effect inside the VM

```sh
ssh -p <vm-ssh-port> admin@<vm-ip> 'cat /tmp/hello.txt'
# expected output:
# hi from VM
```

This confirms the agent actually executed the prompt inside the VM
(the work products land on the VM disk, not on the host — the host
only sees the recording events flowing back over the AH daemon URL).

## Diagnostics

| Symptom                                                                    | Likely cause                                                                                                                           | Fix                                                                                                                                                                                         |
| -------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `failed to start VM` at Step 2                                             | FSKit dev-mode not on                                                                                                                  | See [layered-image-architecture.md §FSKit dev-mode](https://github.com/agent-harbor/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md)                                     |
| Agent exits with `auth: no credentials found`                              | Host has no credentials at the M5 paths                                                                                                | Run the agent's native auth flow on the host first (`claude auth login`, `codex login`, …)                                                                                                  |
| `events.ahr` not created on host                                           | Reverse tunnel never bound (port collision on the daemon REST port)                                                                    | `lsof -iTCP:<port>` on the host; restart the daemon                                                                                                                                         |
| `events.ahr` empty after run                                               | `AH_DAEMON_URL` not propagated into the in-VM agent                                                                                    | Check the daemon log for `recording append` 404s; the VM's `bash -lc` may not have inherited the env (try `--no-record=false` and re-run with `RUST_LOG=ah_cli::agent::in_vm_tunnel=debug`) |
| `ah session view` panels empty but `events.ahr` non-empty                  | Dashboard decoder lagging behind the AHR format                                                                                        | Inspect raw frames via `ah session inspect --raw`                                                                                                                                           |
| WARN line "named VM is being reused as-is" but credentials reach VM anyway | The named VM was previously created by `prepare.sh` Stages 1+2 with the right `--dir` shares — the WARN is precautionary, not an error | None                                                                                                                                                                                        |
| WARN line + agent reports missing credentials                              | The named VM was created before the M5 manifest existed                                                                                | Recreate the VM via `prepare.sh` (or delete + let `ah agent start` create a temporary VM with the right mounts)                                                                             |

## What this procedure does NOT verify

- The cross-OS variant (Linux guest on macOS host) — that path lands
  on Lima, which has its own mount semantics; future M-spec work.
- The Hyper-V / libvirt paths — the M5 manifest's `name` field already
  generalises, but the bootstrap script's `AH_VM_MOUNT_BASE` needs a
  per-orchestrator default (deferred per the M5 status notes).
- AHR streaming under network loss / daemon restart — covered by M3's
  HWM filter contract tests, not exercised here.

For the in-code half of M6 (call-chain + mount-manifest + SSH argv
shape, all without a real VM), see
`crates/ah-cli/tests/agent_start_vm_smoke.rs`.
