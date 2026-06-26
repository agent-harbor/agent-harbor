# Remote Sessions over SSH (`ah task --remote`)

This how-to covers running an Agent Harbor session against a **remote** machine
over SSH: the agent runs locally, but the files it edits and the commands it
launches resolve on the remote host. For the full design see
[`specs/Public/SSH-Remote-Sessions.md`](../../specs/Public/SSH-Remote-Sessions.md);
for the flag reference see the `ah task --remote` entry in
[`specs/Public/CLI.md`](../../specs/Public/CLI.md).

> Status: Linux remote targets (the M4 vertical slice). macOS and Windows
> targets land in later milestones (M5/M6).

## What it does

```
  LOCAL machine                          REMOTE machine (SSH server)
  ────────────────────────               ─────────────────────────────
  ah task --remote user@host             ah-remote-session-daemon
    └─ agent + 2 interpose shims  ──SSH──▶  ├─ AgentFS FS service (one FsCore)
                                            └─ command-exec service (PTY)
```

- The agent's **own** file syscalls are forwarded over SSH to the remote AgentFS
  daemon (FD-less mode — no file descriptors cross the link).
- Commands the agent launches are executed on the remote under a PTY; their file
  I/O runs **remote-local** (against the daemon's loopback socket), so compilers
  and test runners do not round-trip every syscall over the network.
- Recording (`.ahr`), the session socket, followers, and the dashboard are all
  unchanged — only the *source* of the files and the PTY moves to the remote.

## Prerequisites

- SSH access to the remote host (you can already `ssh user@host`).
- A writable working directory on the remote (defaults to a daemon-managed
  scratch path under the remote user's home unless `--remote-workdir` is given).
- The `ah-remote-session-daemon` binary available locally (it is deployed to the
  remote automatically and checksum-verified). Set
  `AH_REMOTE_SESSION_DAEMON_BIN` to point at it explicitly if it is not next to
  the `ah` binary or in the workspace `target/` directory.
- The AgentFS interpose shim built locally (required: in remote mode there is no
  local mount to fall back to). `ah task --remote` errors clearly if it is
  missing.

## Quick start

Key-file auth (recommended):

```bash
ah task --remote user@build-box \
        --remote-key ~/.ssh/id_ed25519 \
        --agent claude \
        --prompt "implement the feature and run the tests"
```

SSH agent:

```bash
ah task --remote user@build-box:2222 --remote-agent --agent codex --prompt "..."
```

Password (read from the environment, never the command line):

```bash
AH_REMOTE_PASSWORD='…' ah task --remote user@legacy-vm --remote-password \
        --agent claude --prompt "..."
```

## Authentication

Auth precedence (highest first):

1. An explicit flag: `--remote-key`, `--remote-password`, or `--remote-agent`.
2. The `[remote] auth` config default (`key` / `password` / `agent`).
3. A key file if one is available (flag or `[remote] key`).
4. The SSH agent (`SSH_AUTH_SOCK`).

Passwords are always read from `AH_REMOTE_PASSWORD` so they never appear in the
process argv or shell history.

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

- **"AgentFS interpose shim not found"** — build it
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
