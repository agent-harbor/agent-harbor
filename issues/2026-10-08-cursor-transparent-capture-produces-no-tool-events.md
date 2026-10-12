# Transparent request capture produces no tool events for cursor

|             |                                                                 |
| ----------- | --------------------------------------------------------------- |
| Status      | open                                                            |
| Recorded    | 2026-10-08                                                      |
| Observed in | agent-harbor `d3ee5f653` (`agents-to-dev-2026-10-02`)           |
| Area        | transparent connect-redirect MITM; cursor Connect/protobuf wire |

## Observed

Both cursor transparent-capture cells fail, deterministically, in every run
since the 2026-10-02 full suite:

```
ah-tui::snapshot_indicator_integration snapshot_indicator_cursor_transparent_request_capture
ah-tui::snapshot_indicator_integration snapshot_indicator_cursor_agent_start_transparent_request_capture
```

```
Error: headless cursor_transparent child exited before recording … passed structural
snapshot validation: AHR replay … should contain at least 2 snapshots, found 0
```

The agent's visible output is only `Connection lost, reconnecting to
https://api2.cursor.sh (attempt 1)… Retry attempt 1…`, which reads like a
connectivity failure and is not one.

## What the retained evidence shows

The failure now retains the MITM's capture directory
(`target/test-logs/ah-tui/request-capture-<pid>/`). It proves the whole
transport works:

- `launcher.json` shows the node connect-redirect shim installed and
  `api2.cursor.sh:443` redirected to the loopback MITM listener.
- 94 intercepted exchanges, 96 of 99 responses `200`. Routing is correct:
  84 went to the scenario backend, 10 (`/v1/traces`) to the provider
  pass-through.
- The scenario really is served. The six
  `POST /agent.v1.AgentService/RunSSE` responses carry the agent's turns and
  its tool calls, and the 51 bidirectional tool-result appends carry
  the results.
  `plaintext_0065.response.body` contains BOTH file-edit frames the test is
  waiting for, by id: `cursor-write-strings` and `cursor-edit-strings`.

So cursor reached the mock, ran the scenario, and wrote the two files. What
never happens is the recorder learning about it. The retained trace log
contains **zero** `EXPECTED` and zero `TOOL_RESULT` lines — only
`[cmdtrace] END … REJECTED(tool_result_snapshots_enabled)`, which is the
config deliberately deferring shim snapshots to protocol tool results that
never arrive. With nothing to gate on, no snapshot is ever taken and the AHR
replay finds none.

## Why this is cursor-specific

- The non-transparent cursor cells (`snapshot_indicator_cursor`,
  `snapshot_indicator_cursor_tui`) pass. There the MOCK is given
  `--notification-socket` and broadcasts the frames it serves; the test
  deliberately withholds that flag in transparent mode
  (`if !transparent_request_capture` in
  `crates/ah-tui/tests/snapshot_indicator_integration.rs`), so in transparent
  mode the MITM is the only possible source of tool events.
- `snapshot_indicator_codex_transparent_request_capture` passes with a floor
  of 15 snapshots, so the MITM's event emission over the notification socket
  works for a JSON/SSE wire. Ordering (the MITM binds the socket long after
  the recorder starts) is therefore not the cause.
- `remote_agent_matrix_cursor_native_tui_lands_on_real_remote_fs` is green,
  so the MITM's cursor-protobuf _allowlist_ scan
  (`parse_agent_shell_commands_from_connect_body`) does work on these frames.

## Not yet established

Which of these is true was not determined, and needs instrumentation rather
than reading:

1. `mitm.rs::cursor_expected_events_from_response` →
   `cursor_proto::parse_agent_write_commands_from_connect_body` returns
   nothing for the mock's `RunSSE` frames. This is the leading candidate: the
   shell-side counterpart of the same parser is proven on this wire, the
   write side is not, and the two frames are present in the body by id.
2. `MitmProxyContext::event_tx` is `None` in this launch, so
   `emit_mitm_events_with_state` is never reached. `ah-cli`'s
   `wrap_command_with_transparent_request_capture` does pass
   `--notification-socket` (pinned by
   `request_capture_wrapper_uses_recorder_notification_socket`), and codex
   argues against this, but it was not observed directly.
3. The events are emitted and the recorder drops them.

The cheapest next step is (1): feed a retained `RunSSE` response body to
`parse_agent_write_commands_from_connect_body` in a unit test. The body is a
committable fixture — it is mock output, not provider traffic.

## Impact

Beyond the two tests: if (1) holds, transparent capture cannot reconstruct
cursor's file-edit tool activity into an AHR at all, while it can reconstruct
its shell activity. The AHR of a transparently-captured cursor session would
then be silently incomplete rather than failing.

## Repro

```sh
cd /home/zahary/ah/dev/agent-harbor
direnv exec . just test-rust-single snapshot_indicator_cursor_transparent_request_capture
# then read target/test-logs/ah-tui/request-capture-<pid>/ and
# target/test-logs/ah-tui/ah-snapshot-trace-cursor_transparent-*.log
```
