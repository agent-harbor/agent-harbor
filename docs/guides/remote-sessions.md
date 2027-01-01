# Remote Sessions over SSH (`ah ssh`)

This how-to covers running an Agent Harbor session against a **remote** machine
over SSH: the agent runs locally, but the files it edits and the commands it
launches resolve on the remote host. The primary command is **`ah ssh
user@host`**; **`ah task --remote user@host`** is a retained alias that resolves
to the same config. For Windows targets see `ah winrm` (scaffolded; M6). For the
full design see
[`specs/SSH-Remote-Sessions.md`](../../specs/SSH-Remote-Sessions.md);
for the flag reference see the `ah ssh` / `ah winrm` entry in
[`specs/CLI.md`](../../specs/CLI.md).

> Status: Linux remote targets over `ah ssh` (the M4/M9 vertical slice, in-place
> default backend). macOS lands in M5 (also `ah ssh`); Windows lands in M6 (via
> `ah winrm`, currently transport-stubbed).

## Modes (server backend)

A remote session's server backend is pluggable (SSH-Remote-Sessions §1.1):

- **In-place (default, no sandbox).** File ops and commands act directly on the
  remote's real filesystem under `--workdir`. No overlay, no workspace
  population — the remote's own working tree _is_ the workspace. This is what
  `ah ssh user@host` (and the `ah task --remote` alias) use unless a mode knob is
  given.
- **`--agentharborfs`.** Run the remote daemon with the AgentHarborFS overlay (copy-on-write
  - snapshots) for isolation/snapshotting on the remote.
- **`--sandbox <profile>`.** Select the sandboxed backend (overlay + a platform
  sandbox profile): the remote agent runs confined by the named profile. A remote
  that cannot apply the profile refuses the launch, naming the profile and the
  reason, before the agent starts; it never runs the session unconfined. No
  remote can apply a profile yet, so every such launch is refused today, with
  exit code 2. See [`ah task` remote mode knobs](../../specs/CLI/task.md).

`--agentharborfs` and `--sandbox` are mutually exclusive.

## What it does

```
  LOCAL machine                          REMOTE machine (SSH server)
  ────────────────────────               ─────────────────────────────
  ah ssh user@host                       ah-remote-session-daemon
    └─ agent + 2 interpose shims  ──SSH──▶  ├─ FS service (in-place real FS,
                                            │   or AgentHarborFS overlay w/ --agentharborfs)
                                            └─ command-exec service (PTY)
```

- The agent's **own** file syscalls are forwarded over SSH to the remote AgentHarborFS
  daemon (FD-less mode — no file descriptors cross the link).
- Commands the agent launches are executed on the remote under a PTY; their file
  I/O runs **remote-local** (against the daemon's loopback socket), so compilers
  and test runners do not round-trip every syscall over the network.
- Recording (`.ahr`), the session socket, followers, and the dashboard are all
  unchanged — only the _source_ of the files and the PTY moves to the remote.

## Prerequisites

- SSH access to the remote host (you can already `ssh user@host`).
- A writable working directory on the remote (defaults to the remote login
  directory unless `--remote-workdir` is given). The daemon's per-session
  scratch directory holds only its sockets, binary and logs, and is the only
  thing teardown removes.
- An `ah-remote-session-daemon` binary for the remote's OS and architecture,
  available locally (it is deployed to the remote automatically and
  checksum-verified). A packaged `ah` probes the remote (`uname -sm`) and
  deploys the daemon it bundles for that platform. Otherwise set
  `AH_REMOTE_SESSION_DAEMON_BIN` to a binary built for the remote, if it is not
  next to the `ah` binary or in the workspace `target/` directory.
- The AgentHarborFS interpose shim built locally (required: in remote mode there is no
  local mount to fall back to). `ah ssh` / `ah task --remote` error clearly if it
  is missing.

## Quick start

Key-file auth (recommended), default in-place mode:

```bash
ah ssh user@build-box \
       --key ~/.ssh/id_ed25519 \
       --agent claude \
       -- "implement the feature and run the tests"
```

SSH agent:

```bash
ah ssh user@build-box:2222 --agent-auth --agent codex -- "..."
```

Password (read from the environment, never the command line):

```bash
read -rs AH_REMOTE_PASSWORD && export AH_REMOTE_PASSWORD
ah ssh user@legacy-vm --password --agent claude -- "..."
```

AgentHarborFS overlay backend (isolation / snapshots on the remote):

```bash
ah ssh user@build-box --agentharborfs --agent claude -- "..."
```

Windows target (WinRM — scaffolded; opening a session currently reports a
documented not-yet-implemented error, full support in M6):

```bash
ah winrm admin@win-host --agent claude -- "..."
```

The retained alias resolves to the same in-place default config:

```bash
ah task --remote user@build-box --remote-key ~/.ssh/id_ed25519 \
        --agent claude --prompt "..."
```

## Authentication

Auth precedence (highest first):

1. An explicit flag: `--remote-key`, `--remote-password`, or `--remote-agent`.
2. The `[remote] auth` config default (`key` / `password` / `agent`).
3. A key file if one is available (flag or `[remote] key`).
4. The SSH agent (`SSH_AUTH_SOCK`).

Passwords are always read from `AH_REMOTE_PASSWORD`, so they never appear in
the process argv. Set it with a prompt that does not echo (`read -rs`), as in
the quick start, so it stays out of your shell history too.

## Config defaults (non-interactive use)

Put defaults under `[remote]` in your config file so CI / scripted runs do not
need the flags:

```toml
[remote]
target = "ci@build-box:22"
key = "~/.ssh/ci_ed25519"
auth = "key"
os = "linux"
workdir = "/srv/ci/work"
```

A flag always overrides the matching config default.

## Lifecycle and cleanup

- On open: the daemon binary is deployed (skipped when the remote checksum
  already matches), launched detached, and its FS + command-exec sockets are
  forwarded to local Unix sockets over the SSH ControlMaster.
- The remote daemon listens only inside the SSH session (no inbound TCP port),
  creates its sockets mode `0600` under a per-session scratch dir, and validates
  the connecting peer's credentials.
- The agent runs in a multiplexer pane that outlives the `ah task` invocation, so
  the remote daemon is given an idle timeout and self-reaps (removing its sockets
  and scratch dir, killing remote children) after the agent disconnects.

## Troubleshooting

- **"AgentHarborFS interpose shim not found"** — build it
  (`just build-interpose-test-binaries`) or install the workspace artifacts;
  remote mode cannot run without it.
- **"ah-remote-session-daemon binary not found"** — set
  `AH_REMOTE_SESSION_DAEMON_BIN` to the built daemon, or build the workspace.
- **"path too long for Unix domain socket"** — a very long `TMPDIR` pushes the
  forwarded socket path past the ~104-byte AF_UNIX limit; point `TMPDIR` at a
  short directory (e.g. `/tmp`).
- **Auth failures** — verify you can `ssh` to the target with the same
  credentials first; `--remote-password` requires `AH_REMOTE_PASSWORD`.
- **Latency** — the agent's own file I/O crosses the network per syscall;
  command file I/O stays remote-local. Large agent-side metadata scans are the
  dominant cost (performance work is tracked in the design's hardening milestone).
