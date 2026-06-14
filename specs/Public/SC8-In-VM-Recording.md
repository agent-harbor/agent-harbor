# SC8 — In-VM Recording Stack

## Status

- Date: 2026-06-14
- Status: Draft / in-development
- Predecessor: SC7 (raw `tokio::process::Command::new(<agent>)` spawn in
  `InVmLocalServices::execute_agent`)
- Successor: SC9 (full MITM CA pre-installed in VM image)

## Goal

When the host CLI launches an agent inside a VM via
`POST /api/v1/vm-sessions/launch`, the in-VM `ah server enrollment-agent`
daemon receives an `ExecuteAgent` pull-RPC and currently spawns the agent
with raw `tokio::process::Command::new`. SC8 replaces that spawn with the
same recording stack `ah agent start` uses on the host: a
`PassthroughRecorder` wrapping the agent under a PTY, writing an AHR file
locally inside the VM, and streaming the captured records back to the
host's REST endpoint so the in-VM session shows up in the host's session
list / Task Details exactly like a local recording.

## Design

### Observers (re-used wholesale from the local path)

The in-VM `InVmLocalServices::execute_agent` constructs a
`PassthroughRecorderConfig` with the same shape `ah agent start` uses on
the host:

- **PTY recorder**: agent runs under a PTY pair (`portable-pty`) so PTY
  bytes are captured in full fidelity (terminal control sequences,
  cursor, alternate screen, etc.).
- **Local AHR file**: the recorder writes to
  `/var/lib/ah/recordings/<session_id>/events.ahr` inside the VM. This
  is the canonical local copy; everything streamed to the host derives
  from it.
- **Session file watcher**: when the agent writes native session JSONL
  (e.g. `~/.codex/sessions/...`), the recorder's existing watcher
  observes it and feeds `RecAgentEvent` records into the AHR.
- **Command-trace shim** (`LD_PRELOAD`/`DYLD_INSERT_LIBRARIES`): if
  installed in the VM image at the canonical path, it's enabled via
  env. If not present, recording continues with PTY + session-file
  observation only and the monitoring capability event marks
  `tool_boundary_source: session-file`.
- **MITM LLM proxy**: deferred to a follow-up SC9 milestone. The MITM
  needs per-VM CA material installed in the guest trust store, which is
  outside the SC8 image recipe. SC8 records its absence in the
  monitoring capability event.

### Upload path

After the agent exits, the in-VM service:

1. Calls `recorder.run().await` (waits for agent exit + recorder
   finalize).
2. Opens the local AHR file via `ah_recorder::reader::AhrReader`.
3. For every `Record` in the file, builds an
   `ah_daemon::uploader::EncodedFrame` and calls
   `AhrUploader::enqueue(session_id, frame)`.
4. Calls `AhrUploader::flush_all_for_shutdown` so the host has
   acknowledged every frame before the RPC returns.
5. Calls `AhrUploader::finalize(session_id, last_seq)`.

The `AhrUploader` is the SAME machinery the daemon uses on the host: it
batches frames, POSTs them to
`POST /api/v1/sessions/{id}/recording/append`, retries with exponential
backoff, and writes a `.uploaded` sidecar marker on disk so a restart
can resume from the last acknowledged sequence.

### Endpoint discovery

The in-VM enrollment-agent reads `bootstrap.json` (carried into the VM
by Tart virtio-fs / cloud-init / fw_cfg) at startup. The host REST URL
lives at `enrollment.server_url` — the same URL the daemon redeems its
SVID against. SC8 plumbs that string through `EnrollmentEntry` into
`InVmLocalServices` at construction time (`with_server_url`).

The host's REST listener already exposes
`POST /api/v1/sessions/{id}/recording/append` and a paired
`recording/finalize`; the same `RecordingAggregator` that local
`ah agent record` clients write to ingests these uploads via
`handlers/recording.rs`.

### Session-id linkage

The host mints a session id when it dispatches `vm-sessions/launch`. The
in-VM service uses a session id of `vm-{vm_id}-{ulid}` (distinct from the
bootstrap `vm_id` but linked via the prefix). The CLI's `vm_session_launch_*`
already returns a `session_id` field in `VmSessionLaunchRestResponse` —
SC8 keeps that as the canonical correlation key the CLI uses to subscribe
to SSE.

The session id used for the AHR upload MUST match the session id the
host's `vm-sessions/launch` handler created and inserted into its
session store, so the SSE subscription serves the same session the
upload populates. The host passes the host-assigned session id back to
the in-VM service inside the existing `ExecuteAgentRequest` envelope
(today the protocol omits this; SC8 extends it with an optional
`session_id` field, falling back to `vm-{vm_id}-{ulid}` when unset for
older clients).

### CLI rendering

`ah codex --sandbox vm` after SC8:

1. POSTs `vm-sessions/launch` (unchanged).
2. The handler returns `status=ready` immediately after dispatching
   `ExecuteAgent` over pull-RPC.
3. The CLI subscribes to
   `GET /api/v1/sessions/{session_id}/events?follow=true` (the existing
   SSE endpoint in `handlers/sessions.rs::stream_session_events`).
4. PTY data events render to the host terminal verbatim; agent events
   surface via the existing TUI replay path.
5. When the host's session store flips status to `Completed`/`Failed`,
   the SSE stream closes and the CLI exits with the agent's exit code.

This is identical to how `ah codex` renders a local session — the SSE
endpoint doesn't care whether the recorder lived on the host or in the
VM, only that the AHR records landed in the host's recordings
directory.

## Failure modes & gaps

| Item                  | Status                                              |
| --------------------- | --------------------------------------------------- |
| PTY recording in VM   | SC8 — implemented                                   |
| Local AHR file in VM  | SC8 — implemented                                   |
| AHR upload to host    | SC8 — implemented (via existing `AhrUploader`)      |
| Host SSE subscription | SC8 — `ah codex --sandbox vm` switches to SSE       |
| Command-trace shim    | SC8 — opt-in if shim is in image; otherwise skipped |
| MITM LLM proxy        | Deferred to SC9 (needs CA in VM trust store)        |
| Snapshot triggers     | Deferred (no snapshot provider inside the VM yet)   |

## References

- `crates/ah-cli/src/server/in_vm_local_services.rs` — the seam SC8
  rewrites
- `crates/ah-recorder/src/passthrough_recorder.rs` — the recorder
  engine
- `crates/ah-daemon/src/uploader.rs::AhrUploader` — the upload client
- `crates/ah-rest-server/src/handlers/recording.rs` — host ingest
- `crates/ah-rest-server/src/handlers/sessions.rs::stream_session_events`
  — host SSE endpoint
- `specs/Public/AHR-Event-Fusion.md` — observer fusion design
- `specs/Public/Command-Execution-Tracing.md` — shim mechanics
- `specs/Public/LLM-API-Proxy-MITM.status.md` — MITM transport status
