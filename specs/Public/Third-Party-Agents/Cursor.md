---
title: Cursor CLI — Remote-Session Integration
status: Draft
last_updated: 2026-07-09
---

# Cursor CLI

Cursor's `cursor-agent` CLI (unstable channel). This document focuses on Agent
Harbor's SSH remote-session integration; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).

## Provider Wire

Cursor talks to its backend over a **protobuf Connect** wire (not JSON/SSE). The
shell tool is delivered inside an `ExecServerMessage`:

- `shell_args` (field 2) — a `ShellArgs` carrying the command to execute.
- `write_args` (field 3) — file-write arguments.

Cursor's `LocalShellExecutor.execute` **requires** the `ShellArgs.parsing_result`
(field 8, a `ShellCommandParsingResult`) to be present; without it, cursor bails
with `spawnError("Parsing result is required")` _before_ it would honour
skip-approval — which is why the write tool ran but the shell tool was inert until
the proxy began emitting `parsing_result`. (`WriteArgs` has no such guard.)

Authentication uses `CURSOR_AUTH_TOKEN` with an isolated home directory.

## Remote Sessions (SSH)

**Status: GREEN (native TUI, proxy-driven allowlist + daemon fd 3/4 provisioning).**

Two cursor-specific pieces were required beyond the standard allowlist model:

1. **Shell-tool framing.** The proxy parses cursor's protobuf `ShellArgs` frame to
   populate the server-owned allowlist (the JSON/SSE tool-command scan cannot see
   cursor's protobuf), and emits the mandatory `parsing_result` so cursor
   self-execs its compound shell command. The command-trace shim then matches and
   routes it to the remote command-exec daemon; cursor's launch helpers
   (`$(realpath …)`, `$(dirname …)`) match nothing and run locally so their stdout
   returns to the launcher.

2. **File descriptors 3 and 4.** Cursor wraps **every** command in a
   bash-state-continuity harness that hard-depends on out-of-band fds —
   `snap=$(command cat <&3) && … builtin eval "$1"; … dump_bash_state >&4`. The
   remote command-exec daemon spawns routed commands under a PTY with only fds
   0/1/2, so on the remote host `cat <&3` failed on the closed fd 3 and the leading
   `&&` chain aborted before the actual command ran. The daemon now provisions fd 3
   (readable, immediate EOF) and fd 4 (writable sink) to every routed command via a
   POSIX-`sh` prologue (`exec 3</dev/null 4>/dev/null; exec "$@"`) that
   re-establishes the descriptors _inside_ the child — after `portable-pty`'s
   `close_random_fds()` runs — then execs the original argv in place. Cursor's
   harness now degrades gracefully (`snap=""`, `dump_bash_state` discarded) and the
   real command runs on the remote filesystem. Agents that don't use fds 3/4 ignore
   them.

## Known Limitations

**None currently blocking** — cursor-native is green. Two layers required
cursor-specific work, both now resolved:

- **Provider MITM / command routing (resolved).** Cursor's protobuf Connect wire is
  invisible to the JSON/SSE tool-command scan, and its `LocalShellExecutor` refuses
  to run without `parsing_result`. The proxy now parses the `ShellArgs` frame to
  populate the allowlist and emits `parsing_result`, so cursor self-execs and its
  command routes.
- **Remote command execution (resolved).** Cursor's bash-state harness depends on
  fds 3/4; the remote command-exec daemon originally exposed only fds 0/1/2, so the
  harness aborted before the real command ran. The daemon now provisions fd 3 (EOF)
  and fd 4 (sink) to every routed command (see above).

**No ACP path:** `cursor-agent` exposes **no ACP server** — it is a native-TUI agent
only. This is a protocol fact, not a defect: the native-TUI path is the supported
and green integration, so there is no ACP fallback if a future native-layer
regression appears.
