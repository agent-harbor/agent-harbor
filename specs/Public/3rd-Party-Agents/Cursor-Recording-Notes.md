---
title: Cursor CLI — Remote-Session Integration
status: Draft
last_updated: 2026-07-19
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

## Multi-Version AHR-Agreement Record-Arm

**Status: GREEN (ScenarioExpectation basis via the transparent MITM + proxy→AHR
broadcast).**

Cursor participates in the per-version compatibility matrix
(`session_file_agreement_cursor` in
`tests/e2e-tests/acp-client-runs-scenario/tests/session_file_ahr_agreement.rs`),
one sub-test per installed version (`AH_INSTALLED_CURSOR_VERSIONS`, pinned via
`AH_CURSOR_BINARY`). The real `cursor-agent` binary runs against the mock proxy
and the AHR it produces is asserted against the scenario
(`cursor_cli_all_events.yaml`) on the `AgreementBasis::ScenarioExpectation` basis.

Cursor is unique among the ScenarioExpectation agents in _how_ it reaches the
mock. The OpenAI/Anthropic-HTTP agents (gemini/qwen/copilot/amp) reach the mock by
a base-URL override; cursor cannot — it speaks its own Connect/protobuf wire and
ignores base-URL overrides (a `CURSOR_API_ENDPOINT` pointed at a localhost mock
makes `cursor-agent` exit 1 on hosted api-key validation). Its only
mock-reachability path is the **production transparent connect-redirect MITM**:
the REST executor launches cursor via `ah agent record -- ah cursor --no-record …`,
whose inner `ah cursor` routes through `AgentStartArgs::run` and — when
`AH_REQUEST_CAPTURE` is set in the agent env — wraps the real cursor-agent in
`llm-api-proxy raw-tls-mitm-launch`, connect-redirecting cursor's real provider
host (`api2.cursor.sh`) to a per-session loopback TLS MITM whose backend is the
mock proxy. Process-scoped CA injection (`NODE_EXTRA_CA_CERTS`/`SSL_CERT_FILE`/
`CURL_CA_BUNDLE`) makes cursor trust the MITM leaf. This is the same machinery
`crates/ah-cli/tests/remote_agent_matrix.rs` drives over `ah agent start`,
forwarded through the REST server's per-agent environment.

The mock's `cursor_proto` backend broadcasts each served AgentService Write onto
the notification socket, and the REST server's proxy→AHR tool-event bridge mirrors
it into the AHR — so the AHR reproduces cursor's genuine tool activity and the
agreement assertion fires for real. The scenario's `writeFile`/`editFile` lower to
cursor's `file_editor` capability, which shares the whole-file-write alias group
with the broadcast's `write_file`, so the expected native tool and the AHR tool
canonicalize equal.

**Archive model.** Cursor emits **no** OpenAI/Anthropic-shaped `tools` request on
the wire (its tool schema is client-side), so `scripts/extract-agent-request.py` /
`capture-agent-archives.sh` cannot produce a cursor request archive the way
amp/copilot do. Cursor is therefore **explicitly exempt** from the request-archive
coverage gate (`scripts/check-agent-archive-coverage.py` `EXEMPT_TOOLS`, logged at
lint time) and pinned with `agent_archive_dir: None`; its agreement is asserted via
ScenarioExpectation + the proxy→AHR broadcast, not a wire-logged tools request.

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
