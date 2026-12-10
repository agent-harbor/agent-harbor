# ah agent record — Recorder for Agent Sessions

**Status:** Draft (approved design direction)
**Audience:** Systems/infra engineers, CLI/TUI developers, agent-integration owners
**Primary goals:**

- Record terminal output of coding agents (e.g., Claude Code, Codex CLI) with **byte-perfect fidelity**.
- Compress **timestamped PTY output bytes immediately** using Brotli.
- Keep all lines effectively **open for modification until session end** (viewer renders live from a vt100 model; final line set is materialized only at export).
- Allow **time-anchored instructions** targeted at the agent, addressable by **byte offsets** into the PTY stream.
- Produce a **final interleaved report** (lines + instructions/events) after the process exits, via full replay.

---

## 1. Overview

`ah agent record` launches a target command under a PTY, streams bytes into a `vt100` parser for faithful live display, and optionally writes a compact **append-only compressed file** of timestamped output. The recorder is UI-agnostic: whether SessionViewer, Agent Activity TUI, or json-normalized output is active, the recorder captures stdout/stderr plus shim streams; UIs only notify it about snapshots and forward shim data. The TUI viewer (Ratatui) renders **directly from the in-memory vt100 model** and overlays annotations; it does **not** tail storage. Always provides real-time IPC communication for snapshot detection and UI interaction, enabling users to start agent tasks from detected snapshots even when no output file is saved. A post-run exporter replays the recording to compute the **final set of terminal output lines** and interleaves them with moments snapshots were taken for reporting and downstream Agent Time‑Travel flows.

**Why this shape**

- Heavy use of `\r` (carriage return) from agents means lines are frequently overwritten. Live display must track a terminal grid (vt100). Persisting raw bytes preserves maximal fidelity and decouples storage from rendering.
- Byte-offset anchoring lets us map instructions to whatever the final line layout becomes after replay.

---

## 2. Terminology

- **PTY bytes**: Raw output bytes read from the master PTY.
- **Byte offset** (`byte_off`): Cumulative count of PTY bytes observed so far (monotonic, 0-based).
- **Instruction**: A user- or system-authored directive associated with an anchor in the PTY stream (by `anchor_byte`).
- **vt100 model**: The terminal state used by the viewer; tracks scrollback, cursor, and cell contents.

---

## 3. Operating Modes & CLI

```
Usage: ah agent record [OPTIONS] -- <CMD> [ARGS...]
       ah agent replay [--session <session-id|file.ahr>] [--fast [--at <TIME>]] [--no-colors] [--print-meta] [--print-llm-traffic [--json]]
       ah agent branch-points [--session <session-id|file.ahr>]
       ah show-sandbox-execution "<CMD...>" --id <execution-id> [--session <session-id|file.ahr>] [--follow]
```

### `record`

- Starts recording and opens the Ratatui viewer immediately.
- Spawns `<CMD ...>` under a PTY; captures output and delivers input transparently.
- Always opens an IPC socket for external instruction injection and real-time snapshot detection, enabling UI interaction even when no output file is saved.
- When launched by the TUI or CLI for task monitoring, establishes an unnamed pipe for streaming SSE-like events to the parent process.

**Key options**

- `--out-file <file>`: Optional compressed output file. When not specified, the daemon writes to the standard session recording directory at `{recordings_dir}/{session_id}/` where:
  - `events.ahr`: Canonical append-only stream of structured session activity and lifecycle events ([`Session-Events.md`](Session-Events.md)).
  - `recording.ahr`: Byte-perfect compressed raw PTY output stream.
  - `{session_id}.ahr`: Used in standalone single-file CLI runs or backward-compatible single-file mode.
  - **At-Rest Encryption (`AHRE` v1) & Unified Encrypted Search Indexing:** `.ahr` files are compressed on the fly using Brotli (`AHRC` block stream) and sealed at rest inside an `AHRE` v1 key-committing AEAD envelope (`AES-256-GCM` / `XChaCha20-Poly1305`) using a per-session DEK derived from the OS Keychain Master Key (`K_ahr` → `K_ahr_dek`), with transparent read-path passthrough for legacy unencrypted `AHRC` files (see [`Encrypted-Chat-History-Database.md` §3.2](Encrypted-Chat-History-Database.md#32-ahr-recording-archive-encryption-at-rest-ahre-v1-envelope)).
  - In addition, the daemon maintains an index of all recorded sessions in the SQLite `recordings_index` table (recording paths, event counts, byte sizes, and timestamps) for instant lookup and hydration, and indexes normalized prompts, assistant turns, and tool/command summaries into the **Unified Encrypted Session & Chat History Index** (`chat_sessions` + `chat_blind_index` with `session_kind = 'coding'`; see [`Encrypted-Chat-History-Database.md`](Encrypted-Chat-History-Database.md)).
  - `{recordings_dir}` defaults to `{AH_HOME}/recordings` where `{AH_HOME}` follows the same location logic as the local SQLite database (see [`State-Persistence.md`](State-Persistence.md)).
- `--out-branch-points <file>`: Optional JSON file with the session branch points (the output produced by the `branch-points` command).
- `--brotli-q <0..11>`: Brotli level (default: 4 for fast/compact balance).
- `--cols <n> --rows <n>`: Initial terminal size; resizes are tracked live. When specified, attempts to resize the current terminal window using Window Ops escape sequences. By default, preserve the size of the current terminal.
- `--ipc <auto|uds|tcp:host:port>`: Instruction injection server transport.
- `--gutter <left|right|none>` and `--line-numbers`: Retired. They selected a column of snapshot indicators beside the agent's terminal (and line numbers drawn into it), which the viewer no longer draws (§6, §6.0.1). Both are still accepted, with the values they took, so existing launch lines keep parsing, and are ignored; neither is listed in the help. The agent's terminal always gets the viewer's whole width.
- `--events-pipe-fd <FD>`: File descriptor of an unnamed pipe for streaming SSE-like events to parent process (used by TUI/CLI for real-time task monitoring).
- **Input injection (`inject_message`)**: every recording session exposes a PTY-backed control channel that can simulate keystrokes inside the launched third-party agent. SessionViewer, the supervisor CLI, or ACP bridges call `inject_message` to feed bytes into the recorder; those bytes travel through the same TTY, are captured in the `.ahr`, and reach the child process exactly as if the user had typed them live (useful for responding to prompts such as sudo passwords).

### `replay`

- Replays the `.ahr` file using the same unified pipeline as recording, but sources events from the stored AHR file instead of live PTY/IPC input (transparently opening the `AHRE` v1 AEAD envelope when encrypted at rest, or reading legacy `AHRC` blocks directly). Events are first fed through TerminalState (containing the single vt100 parser instance), then to the viewer for display. This ensures identical behavior between live recording and replay.

#### `--fast`

- Replay the complete `.ahr` file immediately, producing the file state of all lines. Print the final state to the current terminal.
- The final state is every line the replay still holds, oldest to newest, one per output line: the scrollback above the screen and then every row of the screen, a row the agent never wrote printing as an empty line. The lines are walked in the absolute numbering of §7.7, so past the scrollback cap printing starts at the oldest held line.
- Each line is the row as the terminal formats it: the agent's colors and attributes (bold, dim, italic, underline, inverse) as SGR escapes, starting from default attributes; a run of cells the agent skipped as a cursor-forward (`ESC[<n>C`); and cells that hold only a background color as an erase (`ESC[<n>X`, or `ESC[K` to the end of the row). Every line ends with an SGR reset (`ESC[0m`), so an attribute a line ends in reaches neither the next line nor the shell prompt after the output. Colors are printed whether or not stdout is a terminal; `--no-colors` turns them off.
- When stdout's reader closes early (`ah agent replay --fast | head -1`), the replay ends silently by `SIGPIPE`, as other `ah` commands do.

#### `--at <TIME>`

- With `--fast`: print the state as it was at `TIME` instead of at the end. Every output and resize record whose time is at or before `TIME` is replayed, and later ones are not.
- `TIME` is Unix milliseconds (as the LLM traffic views show an exchange's start) or an RFC 3339 time. Anything else is refused with a message that names `--at`.
- Replay stops at the first record later than `TIME`, so a clock that stepped back mid-recording cannot apply later output after a gap. `--at` does not combine with `--viewer`.
- The LLM traffic views use the same replay for their Terminal tab ([LLM-Traffic-Visualizer.md § Terminal at an exchange](LLM-Traffic-Visualizer.md#terminal-at-an-exchange)).

#### `--no-colors`

Don't emit ANSI color codes when replaying or emitting the final state. With `--fast`, each line is the plain text the colored line shows on a terminal, with no escape sequence and no trailing reset; cells the agent never wrote between two written ones are spaces.

#### `--print-meta`

- Prints metadata and basic stats; does not render.

#### `--print-llm-traffic`

- Prints the session's captured LLM traffic instead of rendering: every request and response the agent exchanged through the LLM proxy, reassembled from the AHR `LlmTraffic` events, each with its head (transport, method, host, path, status, redacted headers), its body (a streamed response as its event sequence), its link to the `LlmRequest` event, and any `LlmTrafficCapReached` notice. `--json` prints the same as one JSON document (`ah_recorder::llm_traffic::LlmTrafficReport`). Traffic is captured only with `[monitoring] record-llm-traffic-in-ahr = true` ([Halt-Discovery.md § LLM traffic capture in AHR](Halt-Discovery.md#llm-traffic-capture-in-ahr)).

### `branch-points`

- Prints to stdout the final set of terminal output lines in the recorded session, interleaved with the snapshot labels.

### `show-sandbox-execution`

- Opens a read/write view of a specific tool execution captured in `.ahr`, similar to attaching to a tmux pane. Usage: `ah show-sandbox-execution "<original command pipeline>" --id <execution-id> [--session <session-id|file.ahr>] [--follow]`.
- The quoted command is exactly what the embedded agent ran (pipelines included) so operators and IDEs can display the true shell invocation; Harbor-aware clients may hide the `ah` wrapper when rendering.
- `--id` matches the execution identifier emitted in recorder events/SSE and stays stable across replays so ACP clients can reconcile telemetry.
- Any keystrokes typed while the command is streaming are forwarded through the recorder’s `inject_message` TTY back into the running process, allowing users to unblock password prompts or interactive menus without leaving the follower view.
- With `--follow`, the command remains open after the process exits so users can scroll recent output; otherwise it exits once the PTY reaches EOF.
- Followers can ask the recorder for **pipeline decomposition** metadata (see below) so they can display the same per-step timeline that the SessionViewer renders locally.

---

## 4. Runtime Architecture

```
Live Recording Pipeline:
[PTY bytes + IPC snapshots] ─▶ [Ordered processing] ─▶ [TerminalState (vt100 parser)] ─▶ [AHR writer] ─▶ .ahr file
                                                                │
                                                                ▼
                                                         [Ratatui viewer] ─► user clicks/keys

Replay Pipeline:
[AHR file events] ─▶ [TerminalState (vt100 parser)] ─▶ [Ratatui viewer] ─► user clicks/keys
```

**Data Pipeline Algorithm:**

1. **Terminal output data and snapshots are received over IPC.** PTY bytes arrive asynchronously from the child process, while snapshot notifications come via IPC from external commands (e.g., `ah agent fs snapshot`).

2. **We order them by time in a best effort way.** When a snapshot IPC notification is received, we drain all pending terminal data buffers to ensure that all recorded app output before the snapshot has been processed. This creates a best-effort chronological ordering of events.

3. **Once they are ordered, they are processed in the same order by the AHR file writer, then by the TerminalState and finally by the viewer.** Events flow through a unified pipeline:
   - First to the **TerminalState** (which contains the single vt100 parser instance)
   - Then to the **AHR file writer** for persistent storage
   - Finally to the **viewer** for real-time display

4. **The viewer uses the information in TerminalState to render the final screen output with the correct colors, each moment at its correct line, etc.** The viewer queries the TerminalState for current terminal content and snapshot positions.

   The native view keeps the text attributes the agent draws with as well as its colors: bold (SGR 1), dim (SGR 2), italic (SGR 3), underline (SGR 4) and reverse (SGR 7) reach the viewer's terminal on the cells the agent set them on, and nowhere else. Dim matters in particular: Claude Code draws its empty-prompt placeholder (`Try "..."`) and its post-turn suggestion dim, and without the attribute they cannot be told from text the user typed. The recorder's vt100 parser does not track blink (SGR 5), hidden (SGR 8) or strikethrough (SGR 9), so those are not reproduced. The viewer's own dimming of the lines after a selected moment's branch point (§6.0.1) is applied on top of the agent's attributes.

- **Single vt100 parser instance:** There is only one vt100 parser, stored in TerminalState, ensuring consistency between recording and display.
- **Unified state:** TerminalState maintains both the terminal display state and snapshot positioning information.
- **Live updates:** The viewer renders directly from TerminalState; storage is not consulted during live recording.
- **Pipeline capture:** The command-trace shim records every shell pipeline (`cmd1 | cmd2 | …`) by emitting `REC_PIPELINE_*` records that describe the pipeline id, each step’s command/argv, PID, start/end timestamps, and byte offsets into the parent execution. Each child process’ stdout/stderr range is tagged so higher-level tools can stream an individual step without replaying the whole execution. This metadata feeds both the REST/ACP APIs and the SessionViewer pipeline explorer. ☐ Not built (checked 2026-11-24): no `REC_PIPELINE_*` record exists in the code, and the shim does not identify pipes or count reads. The per-stage counts are specified as [Command-Execution-Tracing.md CET-AREQ2 – CET-AREQ7](Command-Execution-Tracing.md#pipeline-byte-counts).
- **Session/follower sockets:** `ah agent record --passthrough` keeps two sockets alive: `--parent-recorder-socket` (used by the session recorder to persist `.ahr`) and `--session-socket` (allows multiple followers to attach, receive backlog output, stream live bytes, and inject input back into the PTY).
- **Write to local database & encrypted archive:** Storage consists of the Brotli-compressed `.ahr` recording blob (sealed at rest in an `AHRE` v1 AEAD envelope under `K_ahr_dek`) plus an encrypted full-text summary/turn entry in `chat_sessions` + `chat_blind_index` (`session_kind = 'coding'`).
- On shutdown (child exit, SIGINT), we flush/finish the last Brotli block, seal/persist the `.ahr` archive and unified encrypted search index entry, and then fsync.

### 4.1 Relay guarantees

The live recorder relays between two parties that can each stop reading: the
agent (it is busy, or waits on something else, and leaves its terminal input
unread) and the outer terminal (a stalled terminal client, or a multiplexer
on a loaded host, stops draining the recorder's output). Neither may stop the
relay in the other direction, and nothing either side was given is dropped:

- **Input is never dropped.** Every byte written to the agent's PTY (typed
  keys, pastes, forwarded signals such as Ctrl-C, injected input, terminal
  query replies) is accepted into one ordered queue and delivered as soon as
  the PTY has room; the recorder never discards a write the PTY refused. The
  queue holds up to 1 MiB. A write that would exceed that is refused whole
  (never split) and counted, and the footer says so (below); this takes
  minutes of typing, or a paste of that size, into an agent that reads
  nothing.
- **Input keeps the pieces the terminal sent.** The recorder reads its
  terminal in bursts: one event, then every event already waiting, at
  most 4096 in all. Input the terminal holds is read before the burst is
  handed out, so no part of a burst waits for the next key. The keys a burst forwards
  (a note typed with `tmux send-keys -l` arrives as one) reach the agent's
  PTY in a single write, in order. A key that arrives after the burst, such
  as the Enter pressed 0.3 s after the typing, is a later write. How the
  agent's reads split those writes depends on when it reads, as with any
  terminal. The recorder's own keys (the leader and its follower, the
  palette, an open overlay) stay out of the write. A paste, a mouse event
  or a resize first writes the keys collected before it, so input keeps its
  order. Why this matters: agents tell typing from a paste by how their
  input arrives. Claude Code treats a read of several characters that holds
  a carriage return as a paste, and inserts the return as a line break.
  Forwarding one write per key stretched a typed note into hundreds of
  small writes, and the tail of a burst over 1 KiB waited in the terminal
  for the next key. The Enter pressed after the note therefore reached the
  agent in the same read as the note's tail, and the note stayed in the
  composer with a line break added. An agent that reads nothing for a
  while (still starting, or stopped) receives whatever the PTY queued in
  one read, as it would from any terminal.
- **Output and recording never wait for the terminal.** The agent's output is
  read, written to the AHR and fed to the TerminalState whether or not the
  outer terminal drains what the viewer draws, and keys keep being forwarded
  meanwhile. The viewer's frames are handed to a writer of their own; while a
  frame is still being written, newer frames are skipped and the next one is
  drawn once the terminal has drained, so the screen catches up with
  everything that happened. The runtime UI switch's terminal mode changes go
  through the same writer, in order with the frames. When the recorder
  exits, it gives the terminal up to 2 s to take what is still queued and
  then drops the rest, so nothing is painted after the terminal is restored.
- **The PTY reader waits for events.** It blocks until the PTY has output, the
  agent exits, or the recorder is shut down, and never sleeps while output is
  waiting to be read (PTYE-AREQ1).

#### PTYE-AREQ1: An idle recorder wakes only when something happens

_Authoritative requirement (operator, 2026-11-06; PTYE = PTY Event-driven)._
While the recorded child runs and is silent, the recorder's PTY capture thread
does not wake up: it does not poll the child's state, the PTY, or the child's
process group on a timer. It wakes only for output on the PTY, the child's exit,
or shutdown.

_Why:_ about 77 `ah claude --resume` wrappers on one Mac used 15-40% CPU each
while their agents were idle (measured 2026-11-06); a `sample` showed half the
capture thread in a process-table snapshot taken every ~10 ms.

_Observed by:_ the capture thread's wake-up count over an idle window of a few
seconds is a small constant, not proportional to the window (a test in
`ah-recorder`), and an idle recorded session uses a negligible share of a core
(`crates/ah-cli/tests/quiet_session_cpu_budget.rs`).

Bounded deadlines are not polls and stay: the 100 ms quiet period after the
child exits (for output still in flight) and the grace periods when terminating
the process group. On targets without a kernel exit notification the reader may
use a timed wait.

_Design (serves PTYE-AREQ1):_ on macOS the capture thread blocks in one `kqueue`
watching the PTY master (`EVFILT_READ`), the child (`EVFILT_PROC`/`NOTE_EXIT`)
and a shutdown wake-up (`EVFILT_USER`); on Linux it blocks in `poll(2)` on the
master, the child's `pidfd` and a wake-up descriptor. The process group is
refreshed once, when the child exit is reported and before the leader is reaped
(a zombie leader still pins the group), not on a timer.

#### PTYE-AREQ2: The Linux event-driven path is verified on Linux

_Authoritative requirement (operator, 2026-11-18)._ The Linux half of
PTYE-AREQ1 (`poll(2)` on the master, a `pidfd`, an `eventfd`) is built, run and
measured on Linux, and each Linux-specific hazard below is pinned by a Linux
test in `ah-recorder`:

- **No `pidfd_open`.** On a kernel without it (`ENOSYS`, before 5.3) or where
  a seccomp profile denies it (`EPERM`), registration fails and the recorder
  keeps the timed path: it still delivers all output before `Exit`, reports
  the status, and ends promptly on shutdown.
- **Signals.** A signal that interrupts the wait (`EINTR`) neither ends it nor
  stretches it: an unbounded wait keeps waiting, and a bounded one (the
  post-exit quiet period) still ends at its original deadline.
- **Hang-up.** When the slave closes with output still buffered, Linux reports
  `POLLIN|POLLHUP`: that output is read first, and only then is the bare
  hang-up (reads failing with `EIO`) treated as the end of the stream.
- **Early exits.** An exit before registration is reported at once (zombie:
  readable `pidfd`; already reaped: `ESRCH`), and the wait reports an exit
  even when somebody else reaped the child after registration (the `pidfd`
  stays readable). The wait never blocks on an exit that already happened.
  (What the recorder then sends when the status is gone is not settled here:
  see `issues/2026-11-20-recorder-sends-no-exit-when-its-child-was-reaped-elsewhere.md`.)
- **Wake-ups.** A shutdown wake-up sent at any moment around a wait is never
  lost.
- **Descriptors.** The `pidfd` and `eventfd` are close-on-exec, and a finished
  recorder leaves no descriptor open in the recording process.

_Observed by:_ `pty_wait::tests` and the Linux tests in `pty::tests`, and the
idle measurement in the commit that verified this requirement.

While the relay is degraded the live viewer's footer says so, at its left
edge in the warning color, in both the native view and the Agent Activity
view. Each indication appears once its condition has lasted 1 s and clears
as soon as it ends:

| Footer text                                   | Shown while                                                                                                                                                                                                                                                                               |
| --------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent not reading input (N held)`            | input has waited for the agent's PTY for 1 s without the PTY accepting any of it; `N` is how much (`512 B`, `12.5 KiB`)                                                                                                                                                                   |
| `agent not reading input (N held, M refused)` | as above, after the queue was full and refused `M`; shown from the first refusal until the queue drains                                                                                                                                                                                   |
| `terminal not draining`                       | a frame has waited for the outer terminal for 1 s without the terminal accepting any of it. It is drawn behind the frame the terminal is stuck on, so the terminal shows it as soon as it drains anything                                                                                 |
| `relay stalled Ns`                            | the recorder's event loop has missed its heartbeat (it beats at least every 250 ms) for 2 s or more. The loop cannot draw while it is stalled, so a watchdog paints this over the start of the footer row once a second; the next frame after the loop recovers repaints the whole screen |

When both queues are held up the two notices are joined with `·`.

---

## 5. Outputs

### 5.1 Recording blob: `session.ahr`

- **Purpose:** Durable, minimal, replayable stream of PTY output (+ resize markers) with timestamps.
- **Layout:** Sequence of **independent blocks**. Each block has a tiny uncompressed header followed by a standalone **Brotli stream** of an uncompressed **Records Segment**. When sealed at rest via `encrypt_ahr_archive` ([`Encrypted-Chat-History-Database.md` §3.2](Encrypted-Chat-History-Database.md#32-ahr-recording-archive-encryption-at-rest-ahre-v1-envelope)), the `AHRC` block stream is wrapped in a 5-byte `AHRE\x01` header followed by an `AV\x01` key-committing AEAD envelope (`AES-256-GCM` or `XChaCha20-Poly1305`) bound to `aad = "AH/chat-history/ahr-v1|{session_id}"`. Readers invoke `decrypt_ahr_archive_or_passthrough`, which transparently decrypts `AHRE\x01` envelopes and passes legacy unencrypted `AHRC` files through unchanged.
- **Crash safety:** Each block is self-describing (lengths included). A truncated final block is detectable and ignorable.

#### 5.1.1 Block Header (little-endian)

```
struct AhrBlockHeader {
  u32 magic;            // 'AHRC' = 0x43524841
  u16 version;          // 1
  u16 header_len;       // sizeof(AhrBlockHeader)
  u64 start_ts_ns;      // wall clock ts of the first record in this block
  u64 start_byte_off;   // PTY byte offset immediately BEFORE the first DATA record
  u32 uncompressed_len; // bytes of the Records Segment before compression
  u32 compressed_len;   // bytes of the Brotli payload that follows
  u32 record_count;     // number of records in the segment
  u8  flags;            // bit 0: is_last_block (best-effort)
  u8  reserved[7];      // zero; room for future
}
```

Immediately after the header, `compressed_len` bytes of Brotli payload follow.

#### 5.1.3 Tail hint (`<recording>.tail`)

<!-- cspell:words AHRTAIL -->

A writer that appends to an existing recording must know where its complete
blocks end and the PTY byte offset after them. Without help that means decoding
every block, which is seconds for a recording of hundreds of MB and is paid on
every reopen. A writer configured with `WriterConfig::with_tail_hint(true)` (the
hub's event writers) keeps a **tail hint** next to the recording, in a file named
after it with `.tail` appended (`events.ahr.tail`):

```
struct AhrTailHint {      // 56 bytes, little-endian
  u8  magic[8];           // "AHRTAIL1"
  u64 device, inode;      // the recording's identity; 0, 0 where there is none
  u64 verified_len;       // the prefix made only of complete, valid blocks
  u64 last_block_offset;  // where the prefix's last block starts
  u64 byte_off;           // the PTY byte offset after the prefix
  u64 checksum;           // 64-bit FNV-1a of the 48 bytes before it
}
```

- **A hint, not an authority.** A reopen uses the hint only when it decodes, names
  the same file, the file is at least `verified_len` long, and the block at
  `last_block_offset` is complete and ends exactly at `verified_len`. It then
  validates the blocks after `verified_len` as a full scan would, torn-tail
  handling included. Otherwise it scans the whole file. A missing, torn, stale or
  copied hint costs a full scan, never a wrong append position.
- **When it is written.** After a flush, at most once per MiB appended; on close
  and on finalize after the recording is synced; and on open after a scan that
  went past the old hint. It is never synced and never creates a directory. A
  writer whose file grew behind its back (another writer appended) stops writing
  hints, because it no longer knows the file's PTY byte offset. The last hint
  stays a valid checkpoint.
- **Removal.** Creating (truncating) a recording removes its hint.

#### 5.1.2 Records Segment (uncompressed, then Brotli-compressed)

Each segment is a concatenation of simple fixed/length-prefixed records. **Absolute timestamps** are used for simplicity; deltas may be added later.

```
// Record type tags
const u8 REC_DATA     = 0; // PTY output bytes
const u8 REC_RESIZE   = 1; // terminal resize
const u8 REC_INPUT    = 2; // (optional) input keystrokes, if enabled
const u8 REC_MARK     = 3; // internal markers (rare)
const u8 REC_SNAPSHOT = 4; // filesystem snapshot notification

// Common prefix for all records
struct RecHeader {
  u8  tag;     // one of REC_*
  u8  pad[3];  // zero (alignment/future)
  u64 ts_ns;   // event timestamp (CLOCK_REALTIME in ns)
}

// REC_DATA
struct RecData {
  RecHeader h;          // tag=REC_DATA
  u64 start_byte_off;   // byte offset for the FIRST byte of payload
  u32 len;              // payload length
  u8  bytes[len];       // raw PTY bytes
}

// REC_RESIZE
struct RecResize {
  RecHeader h;          // tag=REC_RESIZE
  u16 cols;
  u16 rows;
}

// REC_INPUT (optional)
struct RecInput {
  RecHeader h;          // tag=REC_INPUT
  u32 len;
  u8  bytes[len];       // raw input bytes (may be redacted)
}

// REC_MARK (reserved for future; not required by MVP)
struct RecMark {
  RecHeader h;          // tag=REC_MARK
  u32 code;             // semantic sub-type
  u32 val;              // optional value
}

// REC_SNAPSHOT - Filesystem snapshot notification
// Written when `ah agent fs snapshot` notifies the recorder of a new snapshot
struct RecSnapshot {
  RecHeader h;          // tag=REC_SNAPSHOT
  u64 snapshot_id;      // ID of the snapshot created
  u64 anchor_byte;      // PTY byte offset at snapshot time
  u16 label_len;        // length of optional label string
  u8  label[label_len]; // UTF-8 label (if label_len > 0)
}
```

**Notes**

- `start_byte_off` is **monotonic** and equals the global count of previously seen PTY bytes; use it to resolve anchors without scanning earlier blocks.
- Blocks typically rotate at ~256–512 KiB uncompressed or ~250 ms, whichever comes first; this bounds replay latency and loss on crash.
- Brotli preset default: **q=4**, `lgwin` auto.

#### 5.1.4 Length limits

Every length in an AHR stream is stated by the stream itself, so readers hold
each one to a limit before they read or allocate it, and writers refuse what
readers refuse. A stream that passes a limit is malformed: the reader returns
`AhrLengthError` (`ah_recorder::format`, inside an `io::Error` of kind
`InvalidData`; `UnexpectedEof` when a length passes the end of the input,
which tail readers treat as a torn final block; `OutOfMemory` when an
allocation within the limits fails). No limit is enforced by aborting or
panicking.

| Limit | Value | What it holds |
| --- | --- | --- |
| Per-field (`MAX_STATED_LEN`) | 1 GiB | Each stated length: a block's `compressed_len` and `uncompressed_len`, each record's payload length, a `SNAPSHOT_BLOB`'s `compressed_size` and `uncompressed_size`. Readers allocate what the input already holds, never more than the input backs, and decode a Brotli payload to its stated length and no further. |
| Counts | the input | A block's `record_count` and a `SNAPSHOT_INDEX`'s entry `count` allocate no more than the entries the input can hold (one record header, 12 bytes, or one index entry, 14 bytes, each). |
| Block records (`MAX_BLOCK_RECORDS_LEN`) | 1 GiB − 1 MiB | The records a writer puts in one block, so the block's lengths stay within the per-field limit after Brotli's worst-case expansion. A writer flushes before a record that would pass it and refuses a record larger than it. |
| Recording decode budget (`DEFAULT_RECORDING_DECODE_BUDGET`, `RECORDING_DECODE_RATIO`) | 1 GiB, or 128 bytes for each compressed byte read when that is more | Every `AhrReader` has a decode budget by default, and it runs across every call the reader serves: `read_all_events`, `read_all_records`, `visit_agent_event_records`, `read_next_block` (a tail that follows a recording block by block), `read_block_records`; `replay_ahr_file` and `keyframes::read_blocks_from` read within one such budget too. These readers do not hold one block at a time: `read_all_events`, `read_all_records` and `replay_ahr_file` keep every record they read. Each block is charged twice its decoded length (`BLOCK_DECODE_COPIES`: the decoded Records Segment, and the records parsed from it while it is held) before it is decoded, and the block that would pass the budget is refused (`OverBudget`). The budget grows with the compressed bytes the reader has read, so honest recordings of many gigabytes read whole (they compress far less than 64 to 1), while a crafted file makes its reader decode at most 1 GiB plus 128 times its own length. The floor is set per process (`AH_AHR_RECORDING_DECODE_BUDGET`, a decimal byte count); a caller that needs another total sets a fixed one with `with_decode_budget`. |
| Snapshot-payload decode budget (`DEFAULT_PAYLOAD_DECODE_BUDGET`) | 8 GiB | AgentHarborFS snapshot export and import (`SnapshotPayloadWriter`, `AhrSnapshotPayloadReader::read_payload`) have a budget of their own, apart from the recording readers' and higher: the recording default does not cap them, and 8 GiB carries a snapshot of about 4 GiB. It holds the total one `read_payload` decodes, across its blocks, the records parsed from them and its compressed blobs. Each decode is charged before it starts: a block twice its decoded length (`BLOCK_DECODE_COPIES`), a compressed blob its stated `uncompressed_size`; the decode that would pass the budget is refused (`OverBudget`). A block the payload's first pass decoded is charged once, so an honest payload is charged about twice its size; further decodes of one block (index entries naming one block) are charged each time. The budget is set per reader or writer (`with_decode_budget`) or per process (`AH_AHR_PAYLOAD_DECODE_BUDGET`, a decimal byte count). `SnapshotPayloadWriter` charges each record as a reader would and refuses the one that would take its payload past the same budget (`OverBudget`), which a REST route answers with 413, not 500. |
| Terminal size (`RESIZE`) | 1–4096 columns, 1–1024 rows, at most 1 Mi (2^20) cells | Replay sizes its terminal grid from `RESIZE` records. A zero axis is refused (`TerminalSizeZero`); a size over an axis or the cell limit is refused (`TerminalSizeOverLimit`). Readers check each `RESIZE` as they parse it, replay checks sizes it is handed in memory, and the recorder refuses a live resize outside the limits before it changes the PTY. The cell limit bounds the grid (vt100 keeps 32 bytes a cell, in a main and an alternate grid: 64 MiB); it does not bound replay scrollback, which costs a row of the terminal's width for each line held. |
| Scrollback cells (`MAX_SCROLLBACK_CELLS`) | 80,000,000 cells | A terminal's scrollback is held in cells (lines times columns), not lines alone: vt100 keeps each scrollback line as a row of the terminal's width, 32 bytes a cell. `TerminalState::new_with_scrollback` holds at most the lines of its width that fit the cap (`scrollback_lines_within_cells`), and replay (`create_branch_points`, `terminal_state_at`) sizes its scrollback for the widest size the recording reaches, as vt100 cannot shorten its scrollback later. 80 M cells is `REPLAY_SCROLLBACK_LINES` (1,000,000) lines of 80 columns, so an 80-column replay keeps every line it kept before, a grid of the viewers' widest 1000 columns keeps 80,000 lines and one of 4096 columns 19,531; replay scrollback costs at most about 2.4 GiB at any width instead of up to 128 GiB. The live recorder's 10,000 lines fit under it at every width. Set per process with `AH_AHR_SCROLLBACK_CELLS` (a decimal cell count). |
| Wire fields | their width | A writer refuses a `SNAPSHOT` label over 65535 bytes, a `SNAPSHOT_BLOB` algorithm over 255 or hash over 65535 bytes, a `SNAPSHOT_INDEX` hash over 65535 bytes, and a record whose stated length disagrees with the bytes it carries: written, each would be truncated and corrupt the stream. |

### 5.2 Snapshots file: `session.snapshots.jsonl`

Append-only NDJSON; each line is a single object written atomically.

```json
// Snapshot created via external IPC
// Optional structured event (moments/snapshots/checkpoints), future-compatible
{
  "id": 45,
  "ts_ns": 1710000000001000000,
  "label": "post-tool",
  "kind": "auto",
  "anchor_byte": 198000
}
```

- Writer resolves `anchor_byte` using the **current** PTY `byte_off` at receipt time when callers supply `anchor:"now"`.
- The viewer maintains an in-memory mirror for instant UI.

### 5.3 Metadata file: `session.meta.json`

Static session facts useful for offline tools:

```json
{
  "version": 1,
  "startedAtNs": 1710000000000000000,
  "cmd": ["agent-cli", "run", "--project", "…"],
  "cols": 120,
  "rows": 40,
  "brotliQ": 4,
  "host": { "os": "linux", "arch": "x86_64" }
}
```

---

## 6. SessionViewer UI — Live and post-session rendering with support for injecting agent instructions at every snapshot

The **SessionViewer UI** is the unified interface displayed by `ah agent record` during live agent sessions and when examining AHR recordings after sessions have ended. It supports both **live session tracking mode** (during active recording) and **post-facto session examination** (when reviewing completed recordings).

- Uses **TerminalState** (which contains the single vt100 parser instance) to render terminal content and maintain snapshot positioning information.
- **TerminalState state machine:** Processes PTY output and snapshot events in chronological order through the unified pipeline, maintaining accurate terminal state at all times.
- **Snapshot positioning:** When a snapshot is recorded, TerminalState associates the snapshot with the line that was active at that moment in the vt100 parser.
- **Terminal viewport preservation:** During replay mode, when the current terminal dimensions differ from the recorded session's terminal dimensions, the viewer renders the recorded terminal content within a bordered frame that preserves the original terminal dimensions. If the current terminal is larger than the recorded session, the viewport appears as a bordered rectangle of the original size, centered or positioned appropriately. If the current terminal is smaller, the viewport is truncated with scrolling controls.
  - **Shared principle (TUI and WebUI):** The agent terminal is a **fixed grid** (cols×rows) that generally differs from the display area, so Agent Harbor **preserves the terminal's grid and adapts the surrounding viewport around it** rather than reflowing the agent. The WebUI live Terminal panel applies the same principle — switching to it resizes the center column to accommodate the fixed grid (widen/collapse sidebar, fit-scale/scroll, or letterbox) and never auto-resizes the agent PTY; see [`WebUI-PRD.md`](WebUI-PRD.md) (Task Details → Live Terminal panel → Terminal size & column layout).

During live recording mode, the terminal content is displayed without a frame to provide an immersive, full-screen experience.

- **Nothing beside the agent's terminal:** The agent's terminal gets the viewer's whole width: the recorder sizes the agent's PTY to every column of the viewer and every row but the status bar's, at the start and on every resize. The viewer draws no column of snapshot indicators or line numbers beside it; a moment is reached by navigating to it (§6.0.1), not by a marker drawn next to its line. (Earlier versions reserved a `▶` gutter column for snapshot indicators, selected with `--gutter`; that design is retired, and `--gutter` and `--line-numbers` are accepted and ignored, §3.)
- **Every resize repaints the whole screen:** Each resize event the viewer receives from its terminal clears the screen and draws the next frame in full, whatever the size is now, even when it equals the size the last frame was drawn at. Between resizes the viewer draws only the cells that changed since its last frame, which is correct only while the terminal still shows that frame, and a multiplexer may change what a pane shows when it resizes it, even when the pane ends at the size it started from. tmux 3.6 does not reflow either screen when a pane's height changes: when the pane gets shorter it deletes the rows below the cursor first, then moves rows off the top (into the history on the primary screen; for good on the alternate screen); when it grows back it pulls the history's rows back and adds blank rows at the bottom. A pane that goes from one height to another and back before the viewer handles the first change (a client attaching at another size, or a viewer loop that is stalled meanwhile) therefore reports the size the viewer already has, over a screen that has lost rows. Drawing only the changed cells over it leaves blank rows, rows moved up, and the stray letters of later frames drawn into them. One full redraw per resize event is the cost; frames between resizes stay diffs. The same applies to the headless recorder's overlay viewer and to the viewer `ah session` opens on a running session.

### 6.0.1 Navigating to a Moment

Each snapshot the recorder takes is a **moment** of the session: a point in the
recording the user can return to and fork from. The user navigates between moments
with the moment keys below and with the timeline. When the user navigates to an
earlier moment, the viewer:

1. **Restores the agent's screen as it was at that moment.** The viewport shows the
   native TUI's terminal grid exactly as the agent had drawn it when the moment was
   recorded: every row, in place, with its colors and attributes, and nothing the
   agent drew after it. For a full-screen agent that redraws its screen (Claude Code,
   Codex), this is that earlier screen, not the line history scrolled to the moment's
   line. The screen is reconstructed by replaying the recording up to the moment's
   byte offset through a vt100 parser (the AHR rewind below). This is the "how the
   agent's TUI looked at that time" view, and the session is ready to be forked from
   there.

2. **Marks the fork point** with a full-width highlighted line, so the user sees
   that the instructions they type continue the session from this moment. The line
   has:
   - A distinct background color (e.g., amber/warning theme color) that is visually
     separate from the agent's own UI chrome
   - Horizontal padding on both sides of the message
   - Text: `"The agent session will be branched here"`

3. **Keeps the instructions box at the bottom** of the screen (fixed position). The
   instructions box does NOT move to the moment's position — this simplifies the UI
   significantly compared to the previous design where the instructions box would be
   injected between terminal lines. The user types their branching prompt in the
   fixed bottom box while viewing the agent's restored screen above. Submitting it
   forks the session from the moment.

Navigating forward to the latest moment, or dismissing the instructions box, returns
the viewport to the agent's current terminal.

```
┌──────────────────────────────────────────────────────────────────────────────────┐
│ $ cargo test                                                                     │
│ running 5 tests                                                                  │
│ test test_a ... ok                                                               │
│                                                                                  │
│ (the agent's screen as it was at the moment, restored row by row)                │
│                                                                                  │
├──────────────────────────────────────────────────────────────────────────────────┤
│ ░░░░░░░░░░░░░░░░ The agent session will be branched here ░░░░░░░░░░░░░░░░░░░░░ │
├──────────────────────────────────────────────────────────────────────────────────┤
│ ? All shortcuts     opus-4 • $3.12 • 45% ctx • 3 halts • 5 changes · 412 MB      │
├──────────────────────────────────────────────────────────────────────────────────┤
│ > Enter branching instructions here...                                         │
│                                                                                │
└──────────────────────────────────────────────────────────────────────────────────┘
```

**AHR Rewind API:** The viewer calls `TerminalState::rewind_to_snapshot(snapshot_id)`
which replays the AHR file from the beginning up to the snapshot's byte offset,
reconstructing the exact terminal state at that moment. This is the core primitive
that enables time-travel through agent sessions. The API returns the terminal screen
contents at the snapshot point, which the viewer renders in the main viewport.

**Navigation:**

- `Ctrl+Shift+Up` / `Ctrl+Shift+Down` (`keys:move-to-previous-snapshot` /
  `keys:move-to-next-snapshot`): Move to the previous/next moment
- The timeline: select a moment to move to it
- The instructions box at the bottom always stays visible

**A pane shorter than the instructions box:** the viewer renders at any pane
size. An instructions box given fewer rows than it needs first shortens its text
area, down to the box's shortest layout, keeping its title and its action bar.
Given fewer rows than that, it shows its top rows, from its title down, and is
cut off at the bottom: the row the user types into stays visible when the box
has at least four rows, its action bar is cut off, and the text cursor is
hidden while its row is cut off. When the box needs at least as many rows as
the pane has above the status row, it takes all of them, starting on the
pane's top row, and no terminal lines are shown above it. A box that fits
leaves the rows above it to the terminal lines, and a jump to a moment
positions them so that the moment's line, drawn as the fork point, is the
last of them, right above the box; a moment with fewer lines before it than
those rows shows the oldest held line on the top row.

### 6.0.2 Runtime UI Switch (native TUI ⇄ Agent Activity)

The SessionViewer and the Agent Activity TUI (see
[`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md)) are two views of the
**same running session**. The user switches between them at run time — pressing
`keys:toggle-agent-activity-ui` or clicking the **switch affordance** in the
status bar, which names its destination (its labels and where it is shown are
in [Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)). The
switch is not a start-up choice:
both view models stay hydrated while hidden (the SessionViewer keeps feeding PTY
bytes to its vt100 `TerminalState`; the Agent Activity view keeps feeding the
structured `SessionEvent` stream), so flipping is instantaneous and loss-free.
When the Agent Activity view is opened for an already-running or recorded
session, it catches up by reconstructing the timeline from the recorded session
events (the AHR `RecAgentEvent` stream, or the daemon's paginated events API per
[`Auto-Daemonization.md`](Auto-Daemonization.md)), then follows live — the same
catch-up path the WebUI uses. The Agent Activity view's header names the
session's agent (`Agent Activity  <agent> session`, e.g. `Claude session`, in
the same concise form as the switch affordance); it never shows a placeholder, and shows no
name when the agent is unknown. When a switch moves between the alternate and
the primary screen (a viewer whose two views use different terminal modes, such
as `ah session view`), the newly shown view is drawn whole on its screen: the
screen it lands on still holds whatever it showed before, so drawing only the
cells that differ from the previous frame would leave stale glyphs behind.

**The live recorder offers the switch too.** The viewer `ah agent record`
shows while it records (and so every `ah <agent>` launch that records the same
way, e.g. `ah claude`) co-owns both views exactly like the post-record viewer,
through the same switchable session and compositor (§6.0.4): it starts on the
native view, whose status bar names the leader that reaches the toggle
(§6.0.5 LRK-AREQ5) and offers no switch affordance
([SVSB-AREQ4](Session-Viewer-Status-Bar.md#svsb-areq4)),
and its Agent Activity view names the recorded agent from `--agent-software`
in its switch affordance. The Agent Activity model is built when the
recording starts and is fed every structured `SessionEvent` the recorder emits
(the stream it forwards to the daemon), buffered from the first event, so it is
caught up whenever it is opened and follows live afterwards; the native
`TerminalState` keeps ingesting PTY output while the Activity view is shown.
While the native view is active, keys keep their live meaning (see "Keys in the
live recorder" below): the toggle is the leader followed by
`keys:toggle-agent-activity-ui` (§6.0.5), and a bare toggle key is the agent's. While the
Activity view is active, keys drive that view and are not written to the agent;
its dismiss (`Esc`) and `keys:focus-dashboard` return to the native view rather
than leaving the recorder, and `keys:close-session-to-dashboard` still closes
the session from either view. The live Activity view has no task-entry
composer: input to the agent is typed in its own TUI. The live recorder keeps the primary screen and
mirrors the agent's mouse-tracking modes onto its terminal (§6.0.5 LRK-AREQ8),
in **both** views, so a switch changes no terminal mode. The headless overlay (`--no-viewer` with the overlay key) is a
separate, read-only native view and does not offer the switch.

**Presence of the switch depends on there being a native view.** The switch
affordance and toggle exist **only when the session has a native third-party
TUI** to flip to — i.e. the record/replay path (`ah agent record`, `.ahr`
replay), which seeds the vt100 `TerminalState` from the recorded terminal (this
includes recordings of an unrecognized agent, whose affordance names the
generic `Native` destination). **Structured-only sessions have no native view** —
most notably the ACP interactive path, which produces only a structured
`SessionEvent` stream and never feeds a PTY into the native `TerminalState`, so
that view would be permanently empty. Such sessions show **no switch affordance**
on either view, their toggle (`keys:toggle-agent-activity-ui`) and the
affordance's click are **inert**, and the status-bar view switcher (§6.0.4)
**omits the native entry** — the user can never land on the empty native view;
the Agent Activity UI is the entire experience. A structured-only **ACP**
session shows the passive `<agent> (ACP)` label in the affordance's place
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)).

### 6.0.3 Click-to-Open-File and Multiplexer Views

The SessionViewer detects file paths in the terminal grid and makes them
clickable. Clicking a path opens the file per
[`Clickable-Identifiers.md`](Clickable-Identifiers.md): in the configured `$EDITOR`
through the active terminal multiplexer (new pane / new window / existing editor
per config), or — when Agent Harbor runs under its own multiplexer or under no
multiplexer — as a **third view** inside the session viewer, a split pane
(horizontal or vertical per config) hosting the editor. Path resolution is done
**eagerly on the executor** — the recorder driving the session, co-located with
the workspace (filename-index match at the viewed snapshot) — and delivered as a
**source map carried in ordinary session events**: link spans persist as existing
AHR `RecAgentEvent` records and stream over the existing session-event API,
correlated to the terminal by `anchor_byte` — the same AHR record type and
correlation that snapshot indicators use (§7, [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)),
so replaying the AHR reproduces both the native TUI and its links with no new
mechanism. The Agent Harbor server/daemon brokers but does not resolve. The viewer
only consumes the map to draw the clickable overlay, hit-test the mouse, and open
on click (no per-click round-trip). Links with multiple candidate targets open a disambiguation
popup rendered by Agent Harbor's own multiplexer. See
[`Clickable-Identifiers.md`](Clickable-Identifiers.md).

### 6.0.4 View Composition — one compositor, no duplicated overlay code

Everything the session viewer stacks on screen — the two switchable primary
views (native TUI and Agent Activity), the in-viewer editor split, the
click-to-open disambiguation popup, the tool-execution follower panes
(`show-sandbox-execution` / `Ctrl+Shift+T`), and modal overlays — is composed by
a **single view-composition layer** built from **`ah-mux-ah`'s building blocks**:
its state-carrying types (`AhPane`, `TerminalState`), its split/layout tree
(`SplitDirection`, `FocusDirection`, the layout nodes), and its render helpers
(`render_terminal_state`, `render_pane_with_border`, `render_tab_bar`) — extended
with a floating-overlay building block for popups (see
[Terminal-Multiplexers/TUI-Multiplexers-Overview.md](Terminal-Multiplexers/TUI-Multiplexers-Overview.md)).
The viewer composes these blocks directly (not by driving the AH-agnostic
`Multiplexer` trait). Splits, popups, focus movement, and z-ordering are
implemented **once** from these blocks and reused by every feature above, rather
than each feature carrying its own bespoke overlay/split code. New viewer surfaces
should be added as panes or overlays composed the same way. How a new pane is laid
out **reuses the existing `SplitMode` algorithm** (`none` = full window, else split;
see `crates/ah-tui-multiplexer/src/session_launcher.rs`) already used to open new
session windows from the TUI dashboard — the same modes and code, not a parallel
scheme.

When a view is opened **full-screen** (`SplitMode::None`) or several views exist
but only one is on screen, the **status bar carries a view switcher**: it shows
the currently displayed view (which session / native TUI / Agent Activity / opened
file) and lets the user move between them — a keyboard shortcut cycles views, and
clicking the switcher opens a sub-menu (an `ah-mux-ah` popup) listing the session's
primary views and each opened file, with the active one marked. With no files open
this switcher **is** the Native ⇄ Activity toggle from §6.0.2; as files are opened
it grows into the full list. It is governed by `session-viewer.view-switcher` and
also drives the tool-execution follower panes.

**Layered rendering (internal to the session viewer).** The session viewer is a
**self-contained Ratatui surface**: it always composes `ah-mux-ah`'s building
blocks _internally_ to split its own screen and render overlays, and it draws each
frame in ordered passes — pane content first, then chrome
(status bar/footer), then an **overlay pass** that draws popups, tooltips, and the
**status-bar sub-menu expanding upward** _on top of_ the pane content, with correct
z-order and clipping. This works the same whether the session viewer runs directly
in a terminal or, when Agent Harbor is launched under an **outer multiplexer**, as
a single sub-window (pane) of that outer mux: the whole viewer occupies one pane and
still splits and overlays _inside_ it. The outer multiplexer therefore only matters
as a **destination for new top-level panes/windows** (the `new-window`
placement of `open.<kind>.placement`, a sibling of the viewer's pane); it never hosts
the viewer's internal splits or overlays. There is no case where Agent Harbor needs
to composite an overlay over an external multiplexer, and no overlay fallback.

**Status bar:** the status bar (footer) is shared by the native view and the
Agent Activity view and is specified in
[Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md): its segments
(the global shortcuts with the inbox bell, the indicators: model, cost,
runway, `N% ctx`, prevented halts, recorded changes; the contextual shortcuts,
the switch affordance and the leader caption), when each is shown, the drop
order and the popups they open. `keys:show-recorded-changes` (default `Ctrl+Shift+S`) opens
the recorded-changes management modal.

- **Task Entry UI:** The instruction entry UI (task_entry) is a fixed-position box at
  the bottom of the screen, following the **Task Entry TUI** specification (see
  [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md)). It is visible in both live and
  replay modes:
  - **Live mode:** Shown at the bottom. The user can type branching instructions while
    the agent continues working above.
  - **Replay mode:** Shown immediately. The user navigates to a snapshot and types
    instructions to branch from that point.

- **No storage tailing:** The viewer never reads `.ahr` during a live session.
- **Keyboard handling:** The SessionViewer processes keyboard input through the `settings.rs` approach, allowing all shortcuts to be remapped. It handles `KeyboardOperations` defined in the settings system, ensuring consistent and customizable key bindings across both live and replay modes.
- **Tool execution followers:** The status bar lists active `show-sandbox-execution` sessions (identified by `execution-id`). Pressing `Ctrl+Shift+T` (default, configurable) opens a modal that renders the follower TTY exactly as recorded; the modal behaves like a tmux pane, letting the user scroll, copy output, or type input. Any keystrokes typed inside the modal are sent through the recorder’s `inject_message` bridge so the underlying third-party agent sees them immediately, which is critical for unblocking commands waiting on interactive prompts (e.g., sudo). Completed executions remain accessible until dismissed, enabling re-watch without leaving the viewer.
- **Pipeline step explorer:** Inside the follower modal a sidebar shows every pipeline associated with the selected execution. Selecting a pipeline reveals its steps; highlighting a step displays per-stream stats (stdout/stderr byte counts, start/end timestamps) and lets the user stream just that step’s output or input. Users can flip between steps without leaving the modal, and ACP clients can render the same UI using the pipeline endpoints described in `specs/ACP.extensions.md`.

### 6.0.5 Leader Key, Command Palette and Mouse in the Live Recorder

The live recorder is the third-party agent's terminal first. An interactive
host-home `ah claude` session in tmux (2026-11-01) showed three ways Agent
Harbor got in the agent's way: the mouse wheel started tmux's own scrolling
(copy mode) instead of reaching Claude Code, which scrolls its own UI on wheel
events; a `?` typed in the middle of a prompt opened Agent Harbor's shortcut
screen instead of typing `?`; and `F4` did nothing (in fleet build 0.6.16,
agent-harbor `4ee2688b`, `SessionViewerViewModel::resolves_key` claimed `F4`
through `SESSION_VIEWER_MODE`'s `keys:toggle-agent-activity-ui` binding, so the
live loop in `record.rs` neither wrote it to the agent nor acted on it; `?`
was written to the agent, but `SessionViewerViewModel::handle_key_event` also
opened the shortcut help on it, which then swallowed the agent's next key). The requirements below are the
operator's decisions of 2026-11-01 (LRK = Live Recorder Keys). They apply to
the live recorder's **native view** (the agent's terminal). The `.ahr` replay
viewer has the leader too, beside its bare keys (LRK-AREQ9). The native
post-record viewer has no agent to type to, keeps its bare keys and has no
leader, and the headless overlay (`--no-viewer` with the overlay key) is
unchanged.

#### LRK-AREQ1: Every key reaches the agent unless it follows the leader

In the native view every key is written to the agent's PTY, with these
exceptions only:

- the **leader key** `keys:ah-leader` and the one key that follows it
  (LRK-AREQ3);
- `keys:inbox-next` and `keys:inbox-prev` while inbox navigation is available
  (LRK-AREQ7);
- keys while one of Agent Harbor's own overlays has the focus: the command
  palette (LRK-AREQ4), the instruction overlay, an incremental search, the
  recorded-changes modal; they take every key, and `Esc` closes them;
- `Esc` after the agent has exited, which closes the recorder (§ "Keys in the
  live recorder").

In particular a bare `?`, a bare `keys:toggle-agent-activity-ui` (`F4`),
`keys:close-session-to-dashboard` (`F10`), `keys:focus-dashboard` (`F1`),
`keys:open-view-switcher` (`F6`), `PgUp`/`PgDn`, `Ctrl+Up`/`Ctrl+Down`,
`Ctrl+S`, `Ctrl+F` and the snapshot keys are the agent's. Each Agent Harbor
command bound to one of them is reached as the leader followed by that key.
While the Agent Activity view is shown keys are Agent Harbor's, as before
(§6.0.2): there a bare `keys:toggle-agent-activity-ui` still returns to the
native view, and the leader followed by it does too.

#### LRK-AREQ2: The leader key is 0x1E (`Ctrl+6`), typed without Shift, and configurable

Approved by the operator 2026-11-11.

`keys:ah-leader` (config variable `ah-leader` under `[tui.keymap]`, like every
other `keys:*` binding) defaults to the control character **0x1E** (`Ctrl+^`),
typed as **`Ctrl+6`**: on common layouts it needs no Shift. It was chosen
because no agent, terminal default, terminal-hosting editor default or known
multiplexer prefix binds it, while through tmux with default settings only the
legacy control bytes are distinguishable and every other shift-free one is
taken (surveyed 2026-11-01, refreshed 2026-11-04 from the programs' key tables,
sources and bundles):

| Key (byte)                             | Taken by                                                                                                                                                                                                                              |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Ctrl+<letter>`                        | Claude Code 2.1.312 binds every one but `Ctrl+Q`; Codex binds `Ctrl+Q` (queue); OpenCode's leader is `Ctrl+X`; tmux `Ctrl+B`, screen and common tmux prefixes `Ctrl+A`, `Ctrl+S`, `Ctrl+T`; zellij `Ctrl+G/P/T/N/H/S/O/Q/B`; XON/XOFF |
| `Ctrl+Space`, `Ctrl+2` (0x00)          | macOS input-source switch; a common tmux prefix                                                                                                                                                                                       |
| `Ctrl+\`, `Ctrl+4` (0x1C)              | Claude Code; the Vim/Neovim terminal escape (`Ctrl+\ Ctrl+N`); abduco/dtach detach; a tmux prefix in use                                                                                                                              |
| `Ctrl+]`, `Ctrl+5` (0x1D)              | Claude Code (`app:openArtifact`), Codex, telnet                                                                                                                                                                                       |
| `Ctrl+/`, `Ctrl+_`, `Ctrl+7` (0x1F)    | Claude Code (`chat:undo`), Codex                                                                                                                                                                                                      |
| `Ctrl+;`, `Ctrl+'`, `Ctrl+,`, `Ctrl+.` | distinguishable only with the kitty keyboard protocol or modifyOtherKeys; plain characters through default tmux                                                                                                                       |
| function keys, double `Esc`            | Byobu, user tmux bindings (`F12`), missing function rows; Claude Code and Codex rewind                                                                                                                                                |
| **`Ctrl+6` (0x1E)**                    | **nothing surveyed**                                                                                                                                                                                                                  |

Each spelling of the leader is lost in some host, so the keymap accepts every
spelling a terminal sends for it and the status bar names the one that works:

- the keymap matches the leader as the raw byte 0x1E; as `Char('6')` or
  `Char('^')` with Control, with or without Shift (crossterm's decoding of the
  byte and of the kitty keyboard protocol); as CSI-u (`CSI 54;5u`,
  `CSI 54;6u`, `CSI 94;5u`, `CSI 54:94;6u`); and as xterm modifyOtherKeys
  (`CSI 27;5;54~`, `CSI 27;6;54~`, `CSI 27;5;94~`), which is tmux's default
  `extended-keys-format` and which the recorder's input decoder (the vendored
  crossterm parser) decodes to the same key;
- it enters leader mode on a key **press** only: a release (the recorder
  enables release reporting) and an auto-repeat of a held leader do nothing,
  and do not reach the agent;
- plain `Ctrl+6` is eaten or dead in Terminal.app (it beeps), the VS Code and
  Cursor terminal on Linux and Windows (`workbench.action.focusSixthEditorGroup`,
  in the default `terminal.integrated.commandsToSkipShell`), Zed's macOS pane
  keymap and GUI Emacs (`digit-argument`); there `Ctrl+Shift+6` delivers 0x1E;
- `Ctrl+Shift+6` is eaten in kitty (`kitty_mod+6`), WezTerm (`ActivateTab(5)`)
  and Windows Terminal (`OpenNewTabProfile5`); there `Ctrl+6` delivers 0x1E;
- the leader caption and the command palette name the leader `Ctrl+6`, or
  `Ctrl+Shift+6` where only the shifted form arrives (`TERM_PROGRAM` is
  `Apple_Terminal`, `zed`, or `vscode` on Linux and Windows). Behind a
  multiplexer, which sets `TERM_PROGRAM` to its own name, they name `Ctrl+6`.

A program the agent runs in its own terminal may bind 0x1E (Vim's alternate
file); the leader pressed twice writes one leader to the agent (LRK-AREQ3).

**The followers are mnemonic.** After the leader:

| Follower | Binding                        | Action                                                                                                                                                                 |
| -------- | ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `h`      | `keys:open-command-palette`    | opens the command palette (LRK-AREQ4); `?` (`keys:show-help`) does too                                                                                                 |
| `c`      | `keys:show-context-breakdown`  | opens the [context breakdown](Session-Viewer-Status-Bar.md#context-breakdown) popup                                                                                    |
| `$`      | `keys:show-cost-breakdown`     | opens the [cost popup](Session-Viewer-Status-Bar.md#cost-popup)                                                                                                        |
| `a`      | `keys:show-account-popup`      | opens the [account popup](Session-Viewer-Status-Bar.md#account-popup)                                                                                                  |
| `v`      | `keys:show-version-popup`      | opens the [version popup](Session-Viewer-Status-Bar.md#version-popup)                                                                                                  |
| `Tab`    | `keys:switch-to-ah-tui`        | runs `keys:toggle-agent-activity-ui`: switches to the AH TUI (the Agent Activity view), and from it back to the agent's terminal                                       |
| `t`      | `keys:open-workspace-terminal` | opens a terminal in the task's workspace, or focuses the one already open ([TUI-PRD.md § Task Window and Workspace Tools](TUI-PRD.md#task-window-and-workspace-tools)) |
| `g`      | `keys:open-workspace-changes`  | opens the configured VCS changes viewer on the task's branch, or focuses it                                                                                            |
| `e`      | `keys:open-workspace-editor`   | opens the configured editor on the task's workspace, or focuses it                                                                                                     |

They are bindings of the session viewer's keymap like every other `keys:*`
binding, resolved after the leader only, so a bare `h`, `c`, `$`, `a`, `v`,
`t`, `g`, `e` or `Tab` is still the agent's in the native view and the view's own key elsewhere. The
workspace tools' followers `t`, `g` and `e` and the switch's `Tab` are the
operator's assignment of 2026-11-17 (`t` for the terminal; the switch is also
leader `F4`). The
context breakdown's follower is `c` only: `keys:toggle-context-sidebar` (`F2`)
is a bare key of the Agent Activity view, where it toggles the context sidebar,
and is not a follower in the native view or a key of the post-record and
replay viewers. Every other Agent Harbor command keeps its own key as its
follower (LRK-AREQ3: leader `F4`, leader `F10`, leader `PgUp`).

The no-Shift rule is the leader's: it is pressed with every command, so it
must be reachable without a chord on every layout. A follower may need Shift:
`$` does on most layouts, and a follower matches with or without Shift.

#### LRK-AREQ3: After the leader

The leader is not written to the agent. It puts the viewer in **leader mode**
until the next key press, which is resolved against the session viewer's
keymap (the same `keys:*` bindings, with user overrides):

- a mnemonic follower (LRK-AREQ2) runs its command: `c`, `$`, `a` and `v`
  open their popups, `Tab` switches to the AH TUI, `t`, `g` and `e` open the
  workspace tools;
- a key bound to an Agent Harbor command runs that command, exactly as the
  bare key did before LRK-AREQ1 (e.g. leader `F4` switches views, leader `F10`
  closes the session, leader `PgUp` scrolls Agent Harbor's scrollback);
- `keys:open-command-palette` (`h`) and `keys:show-help` (`?`) open the
  command palette (LRK-AREQ4);
- the leader again writes one leader to the agent;
- `Esc` leaves leader mode;
- any other key leaves leader mode and is discarded: it was meant for Agent
  Harbor, so it must not reach the agent. A paste in leader mode likewise
  ends it and is discarded.

Leader mode has no timeout. The follower key is never written to the agent.
In the Agent Activity view, whose keys are Agent Harbor's already, the
leader changes nothing: the key after it acts as the bare key does there
(leader `PgUp` scrolls the Activity view, leader `F2` toggles its context
sidebar), except that `h` and `?` open the command palette, the mnemonic
followers act as in the native view, and the leader twice writes nothing.

#### LRK-AREQ4: Leader then `h` opens the command palette

The command palette is an overlay listing **every** Agent Harbor command the
live recorder offers, one row per command: its name (the operation's
description, as the `?` help names it) and its keys, written as the full
sequence with the command's mnemonic follower where it has one (`Ctrl+6 Tab`,
`Ctrl+6 c`, `Ctrl+6 F10`; inbox commands without the leader). The leader
`?` opens it too. At the top is a
search field. While the palette is open:

- typing a printable character edits the search, and the list shows only the
  commands whose name contains every typed word, case-insensitively, in the
  palette's order; `Backspace` edits it; a paste is typed into the search,
  each line break as a space;
- `Up`/`Down` (and `Ctrl+P`/`Ctrl+N`) move the selection, which starts on the
  first listed command and stays on a listed one as the search narrows;
- `Enter` closes the palette and runs the selected command exactly as its keys
  would (running "Switch to the Agent Activity view" flips to it); a command
  of the native view (scrolling, search, snapshots, the instruction overlay,
  the recorded-changes modal) run from the palette over the Agent Activity
  view shows the native view first;
- `Esc` closes it, and a click outside it closes it;
- no key reaches the agent.

#### LRK-AREQ5: The status bar names the leader

The native view's status bar always names the resolved leader in its
leftmost item (operator, 2026-12-02), `Ctrl+6 then` (compact `Ctrl+6 …`: the
`{leader}` widget and the template's text after it, Session-Viewer-Status-Bar.md
SVSB-AREQ20),
the post-leader keys following it, and clicking that
caption enters leader mode. Each command in the row shows only its
post-leader key before its label (`n New conversation`, `? All shortcuts`,
`t Shell`); keys that need no leader are written whole
(`Alt+] Next in inbox`). Clicking a label runs its command without the
leader. While leader mode is active the status bar lists the most prominent
followers instead. The bare-key hints of earlier versions (`F4 Switch to AH
TUI`, `F10 Close session`) are not shown: their keys are followers now. The
caption is shown while any leader command is shown and drops after all of
them; by default shortcuts drop before the session indicators, by the
priorities the template gives them
([SVSB-AREQ14](Session-Viewer-Status-Bar.md#svsb-areq14),
[SVSB-AREQ15](Session-Viewer-Status-Bar.md#svsb-areq15)). The caption's forms,
its place, the leader-mode row and the drop order are in
[Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#leader-mode).

#### LRK-AREQ6: The native ⇄ Agent Activity switch is a follower

`keys:toggle-agent-activity-ui` (`F4`) is reached through the leader in the
native view (leader `F4`); a bare `F4` is the agent's. The native view shows
no switch affordance
([SVSB-AREQ4](Session-Viewer-Status-Bar.md#svsb-areq4)); the command palette
offers the switch, and the Agent Activity view's affordance flips back.
Everything else in §6.0.2 holds.

#### LRK-AREQ7: Inbox next/prev need no leader; Next is a status-bar button

`keys:inbox-next` (`Alt+]`) and `keys:inbox-prev` (`Alt+[`) are the one
exception to LRK-AREQ1: while inbox navigation is available to the viewer
(an inbox source is attached: the server's inbox order of
[Inbox-Prioritization.md](Inbox-Prioritization.md)), they act without the
leader, and the status bar's left group shows the bell with its count
(`🔔 N`) and `Alt+] Next in inbox` of
[Agent-Activity-TUI-PRD.md → Inbox and Progress in the Status Line](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line);
a click on `Next in inbox` does what `Alt+]` does, and Prev has no button
(placed per [Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments),
SVSB-AREQ14). While
no inbox source is attached the two widgets are absent and `Alt+]`/`Alt+[` are
the agent's like any other key. They are listed in the palette while available.

**Not yet wired.** The widgets, the keys, the bell's inbox list and Next's
focus of an item's own pane are implemented (`SwitchableSession` in
`crates/ah-tui/src/switchable.rs`), but no production viewer attaches an
inbox source: `SwitchableSession::set_inbox_source` is called only from
tests, and the live recorder (`crates/ah-tui/src/record.rs`) attaches none.
So today every session behaves as one with no inbox source. The server's
inbox exists (`GET /api/v1/inbox`, read by `ah inbox list`); planned is an
inbox source adapter over it through the daemon, attached by the live
recorder and the session viewers
([Session-Viewer-Status-Bar.md → SVSB-AREQ14](Session-Viewer-Status-Bar.md#svsb-areq14)).

#### LRK-AREQ8: The mouse follows the agent's mouse tracking

tmux (with `mouse on`) and most terminal emulators deliver mouse events to the
program in a pane only while that program has enabled mouse tracking;
otherwise they act on the wheel themselves (tmux enters copy mode). The live
recorder therefore **mirrors the agent's mouse-tracking modes onto its own
terminal**:

- When the agent enables a tracking mode (DEC private modes `9` X10, `1000`
  press/release, `1002` button motion, `1003` any motion), the recorder
  enables the same mode on its terminal; when the agent disables it, so does
  the recorder. The recorder always asks its terminal for SGR encoding
  (`1006`) while any tracking mode is on, to parse every event unambiguously.
  On exit, and when the agent exits, the recorder disables every mode it
  enabled.
- While mirrored, a mouse event over the agent's terminal area is written to
  the agent's PTY, re-encoded in the encoding the agent asked for (SGR `1006`,
  SGR-pixel `1016` treated as SGR, URXVT `1015`, UTF-8 `1005`, else the
  default X10 form; when the agent has enabled more than one, SGR wins, then
  URXVT, then UTF-8) with coordinates relative to the agent's terminal, and
  only the event kinds the agent's mode reports: presses, releases and wheel
  steps (buttons 64/65, horizontal 66/67) for `1000` (`9`: presses only), plus
  drags for `1002`, plus motion for `1003`. The wheel therefore reaches the
  agent and tmux does not enter copy mode.
- Events over Agent Harbor's status row are the recorder's: they click the
  row's click targets
  ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#click-targets-and-mouse)),
  among them the leader caption, which enters leader mode, so the follower
  list is discoverable by mouse. While the Agent
  Activity view is shown every mouse event is that view's.
- **When the agent tracks no mouse mode**, the recorder enables none: the wheel
  scrolls the **outer terminal** (tmux copy mode over the pane's history, or
  the terminal emulator's scrollback), and the terminal keeps its own text
  selection. Agent Harbor's own scrollback is reached from the keyboard (leader
  `PgUp`/`PgDn`). The recorder does not capture the mouse for itself while the
  agent does not, because that would take selection and scrollback from every
  agent that leaves the mouse alone.

A runtime switch (§6.0.2) changes no terminal mode, because the mirrored modes
follow the agent, not the view.

#### LRK-AREQ9: The `.ahr` replay viewer has the leader

Approved by the operator 2026-11-17: the `.ahr` replay viewer
(`ah agent replay --viewer`, which the dashboard opens for a finished
session) has the leader. Defaults set by the manager, 2026-11-17, open to the
operator's override: its leader-mode row lists only the followers that apply
in a replay (`c`, `$` and `v`); its status row shows the leader caption; its
bare keys stay bare beside the leader.

- **The leader.** `keys:ah-leader`, with the user's `[tui.keymap]` overrides,
  in every spelling LRK-AREQ2 lists. The replay viewer reads its keys as
  crossterm events through the same vendored parser as the recorder, so the
  raw byte 0x1E, `Char('6')` or `Char('^')` with Control (with or without
  Shift), the CSI-u forms and the modifyOtherKeys forms all arrive as the
  leader. It enters leader mode on a key **press** only: a release and an
  auto-repeat of a held leader do nothing.
- **Bare keys stay bare.** The replay viewer has no agent to type to, so its
  own keys act without the leader, as before: `q`, `i`, `/`, `Up`/`Down`,
  `PgUp`/`PgDn`, `[`/`]`, the snapshot keys and `Esc` (twice to quit). A bare
  `c`, `$` or `v` opens nothing.
- **After the leader.** Leader mode lasts until the next key press, with no
  timeout:
  - `c` (`keys:show-context-breakdown`) opens the
    [context breakdown](Session-Viewer-Status-Bar.md#context-breakdown),
    `$` (`keys:show-cost-breakdown`) the
    [cost popup](Session-Viewer-Status-Bar.md#cost-popup) and `v`
    (`keys:show-version-popup`) the
    [version popup](Session-Viewer-Status-Bar.md#version-popup); a follower
    matches with or without Shift;
  - `Esc` leaves leader mode, and does not start the viewer's exit
    confirmation;
  - any other key leaves leader mode and is discarded: the leader again, the
    live recorder's other followers (`h`, `?`, `a`, `Tab`, `t`, `g`, `e`) and commands
    (`F4`, `F10`, `F6`), and the viewer's own bare keys (leader `q` does not
    quit).

  The replay viewer has no command palette (LRK-AREQ4); its leader opens only
  the three popups.

- **Focus.** While the instruction overlay, an incremental search or a
  status-row popup has the focus, it takes the leader like any other key.
- **The status row.** The row names the leader with the caption of LRK-AREQ5,
  in the same forms and place, and a click on it enters leader mode. While
  leader mode is active the row is the replay viewer's leader-mode row
  ([Session-Viewer-Status-Bar.md § Leader mode](Session-Viewer-Status-Bar.md#leader-mode)).
- **The mouse.** LRK-AREQ8 does not apply: the replay viewer keeps the mouse
  for itself, as before. Its wheel scrolls its view, and its row's segments
  open their popups on a click.

### 6.0.6 The Cursor

The session viewer draws the agent's terminal itself, from its
`TerminalState`, so the agent's cursor movements never reach the outer
terminal as such: the viewer has to put the outer terminal's one hardware
cursor where the agent's cursor is, the way tmux does for each of its panes.
A host-home `ah claude` session in tmux (2026-11-03) showed the cursor away
from Claude Code's input line; the reproduction and the cause are in
`issues/2026-11-03-the-live-viewer-shows-the-cursor-away-from-the-agents-input-line.org`.
The requirements below (CUR = cursor) hold for the live recorder and
`ah session view`. The `.ahr` replay viewer and the headless recorder's
overlay draw the session viewer without the switchable session: they place a
shown cursor as CUR-AREQ2 to CUR-AREQ4 say, but neither move a hidden cursor
to its cell nor mirror the shape.

#### CUR-AREQ1: A cursor per nested terminal

The viewer keeps, for every nested terminal it shows (today the agent's
terminal; each pane of a future in-house multiplexer the same way), the
cursor as the program in it last set it: its position in that terminal's
grid, whether it is shown (DECTCEM, `CSI ? 25 h/l`) and its shape (DECSCUSR,
`CSI Ps SP q`, `Ps` 0–6; an undefined `Ps` is ignored and a soft reset,
DECSTR `CSI ! p`, restores the default shape). The building block is
`ah_mux_ah::cursor` (`PaneCursor`, `PaneViewport`, `FrameCursor`).

#### CUR-AREQ2: The focused terminal's cursor is the hardware cursor

When the nested terminal has the focus and no overlay of the viewer's own has
it (CUR-AREQ3), every frame shows the hardware cursor at that terminal's
cursor cell, translated to the screen: offset by the region the terminal is
drawn in and by the viewer's scroll position, and placed on the row that
shows the cursor's grid row (the instructions box of §6.0.1 is drawn below
the terminal's rows, so it moves none of them). The hardware cursor is visible exactly when
the program shows its cursor, and has the program's shape. A cursor the
program hides is still moved to its cell, as tmux does: Claude Code, for one,
hides the terminal cursor and draws its own, but keeps the hidden cursor at
its input, where an input method opens its composition and a screen reader
follows it. The cursor moves with every change the program makes: typing
that advances it, multi-line input, output the program streams elsewhere on
its screen while its cursor waits at the prompt. Every cell of the program's
line is drawn in the column the program wrote it to, so the cursor stays
next to the text it follows: a wide character (CJK, most emoji) covers its
two columns and nothing is drawn for its second one.

#### CUR-AREQ3: A focused overlay owns the cursor, and gives it back

While one of Agent Harbor's own overlays takes the keys, the cursor is that
overlay's: the command palette (LRK-AREQ4) and the incremental search (drawn
over the status row) show it after the typed text, the instruction entry in
its text area, and a live pane hosted beside the agent's terminal that has
the focus (an editor, §6.0.3) shows its own program's cursor; overlays
without a text input (the recorded-changes modal, the `?` shortcut help, a
popup menu) hide it. Agent Harbor's own inputs use the terminal's default
shape (`CSI 0 SP q`, the user's configured cursor). When the overlay closes,
the next frame shows the nested terminal's cursor again, with its visibility
and shape. Leader mode (LRK-AREQ3) does not move the cursor. The Agent
Activity view (§6.0.2) has no text input in the live recorder and hides the
cursor; switching back to the native view restores the agent's.

#### CUR-AREQ4: A cursor scrolled off screen is hidden

When the user scrolls Agent Harbor's scrollback (leader `PgUp`) so that the
row holding the agent's cursor is not on screen, the hardware cursor is
hidden; scrolling back to it shows it again.

#### CUR-AREQ5: The cursor is part of the frame

The cursor's position, visibility and shape are written with the frame they
belong to, after its cells, in one write to the terminal (the live recorder's
frames are committed whole, §4.1). The frame starts by hiding
the cursor, so it is never visible at a cell the frame is drawing, and a
shape change is written only when the shape changes. When the viewer exits it
restores the terminal's default shape.

### 6.1 Pipeline Explorer UX (Detailed)

In SessionViewer every tool execution already records a moment (§6.0.1), shown with an inline banner when the user navigates to it. Pipeline insight is an extension of that system: when the user is on a moment whose underlying command formed a pipeline (e.g., `find … | grep … | head`), the footer advertises the shortcut `P Pipeline Details`; pressing `P` toggles a context sheet for that command. Power users can also call `Ctrl+Shift+P` to open the sheet for the currently followed execution without moving focus.

**Layout**

```
┌─────────────────────────────── Terminal / Follower PTY ───────────────────────────────┬───── Pipeline Context Sheet ───┐
│ moment ▸ find . -type f                                                              │ Pipelines ▾ (Execution: exec…) │
│   │ snapshot #42                                                                    │ ┌────────────────────────────┐  │
│   │ P Pipeline Details (footer shortcut)                                            │ │ #3 find | grep | head   8s│  │
│                                                                                     │ │ #2 npm test            45s│  │
│  (Live terminal output; dimmed slightly when sheet focused)                         │ │ #1 env-setup             2s│  │
└──────────────────────────────────────────────────────────────────────────────────────│ └────────────────────────────┘  │
                                                                                        │ Step timeline + line-graph pane│
                                                                                        └────────────────────────────────┘
```

- **Pipeline list (upper card):** Displays all pipelines detected in the selected execution, newest first. Each row shows ordinal number, friendly label (derived from the left-most command), elapsed time, status chip, and a tiny line graph representing stdout volume. Hovering a row previews its steps below; pressing `Enter` drills in.
- **Step detail pane:** When a pipeline is selected, the lower portion of the sheet renders the per-step timeline: each step is a horizontal bar proportional to execution time, colored by status (success = teal, error = amber, terminated = magenta). Selecting a step reveals:
  - Command/argv, PID, CWD, exit code.
  - Byte counters for stdout/stderr/stdin with mini “live” meters during execution.
  - Action buttons: `Follow Step` (streams only this step’s stdout/stderr into a dedicated mini terminal), `Copy Command`, `Jump to Snapshot` (navigates the main timeline to the snapshot closest to the step start), and `Branch Here`.
- **Output micro-terminal:** Beneath the metrics, a 12-line micro terminal shows a live tail of the chosen step (mirroring `_ah/tool_pipeline_stream`). Expert users can split it with `Ctrl+Shift+Enter` to detach the micro terminal into a full-height pane while keeping the step list visible.

**Interactions**

- Mouse: within the sheet, clicking a pipeline row focuses it; scroll wheel over the list switches pipelines without affecting main terminal focus.
- Keyboard: while the sheet is open, `Tab` moves focus between the pipeline list, step timeline, and micro terminal. `Alt+Up/Down` navigates pipelines; `Alt+Left/Right` moves between steps. `P` (from the terminal) opens/closes the sheet when the user is on a pipeline's moment. `F` toggles “Follow Step” streaming, `B` branches a new session at the step snapshot, `S` opens the snapshot inspector.
- Hover tooltips show derived metadata (e.g., “stdout 3.4 MiB, truncated”).

**Visual design cues**

- Sheet background uses a slightly darker shade than the terminal (e.g., #0f141a vs #0b1016) with neon cyan accent bars to match the SessionViewer brand.
- Pipeline rows use a subtle frosted-glass effect (semi-transparent cards with blur) so the animated terminal grid behind remains visible, giving a “flashy” effect without sacrificing readability.
- Line-graph overlays and step bars animate in (slide + fade) when the sheet appears, making the feature feel lively while keeping transitions under 200 ms to respect expert workflows.

**Activation from other contexts**

- From the follower tray: selecting an execution automatically opens the sheet if the execution contains pipelines; otherwise a toast hints that no pipelines were captured.
- From the timeline: selecting a pipeline's moment moves the main terminal to that moment and opens the sheet focused on the associated pipeline.

All UI states (open/closed, selected pipeline/step, follow mode) are exposed via the telemetry API so Scenario Format tests can assert deterministic rendering.

**Key interactions**

- Scroll: PgUp/PgDn / Mouse
- Task Entry UI: `keys:move-to-previous-snapshot` activates instruction entry at latest snapshot, `keys:move-to-previous-snapshot`/`keys:navigate-up` (previous snapshot), `keys:move-to-next-snapshot`/`keys:navigate-down` (next snapshot)
- Insert instruction: `i` or mouse click → overlay → submit
- Incremental search with `/`
- Support all standard short-cuts from `less` and `more`
- Navigate nearest instruction: `[`/`]` (prev/next by anchor)
- Quit: `Esc` (double-press to exit) in the post-record viewer; in the live
  recorder `keys:close-session-to-dashboard` (default `F10`), because there
  `Esc` is the agent's (below)

**Keys in the live recorder (`LiveRecording`)**

The live viewer is the agent's terminal first: every key it does not keep for
itself is written to the agent's PTY, encoded as a terminal would
(`terminal::key_event_to_bytes_with_features`, honouring the agent's
application-cursor mode), and a paste is written as one piece, wrapped in
`ESC[200~` … `ESC[201~` when the agent enabled bracketed paste.

- **Forwarded** (among them): printable keys, `Enter` (CR; it confirms the
  agent's dialogs and submits its prompt), `Ctrl+<letter>` including `Ctrl-C`,
  `Backspace`, the arrows (`Up`/`Down` reach the agent's prompt history),
  `Tab` and `Shift+Tab`, `Home`/`End`, function keys the viewer does not bind.
- **`Esc`** is the agent's while the agent's TUI is in the foreground: every
  press, the first and any later one, is written to the agent, idle or busy,
  so the agent's own `Esc` behaviour applies (interrupt a turn, close a dialog
  or a startup review, Claude Code's and Codex's own double-`Esc` gestures).
  Agent Harbor never takes `Esc` from a running agent and shows no "press
  again" prompt. The viewer keeps `Esc` only for its own overlays while one is
  open: it dismisses the instruction overlay or ends a search. After the
  agent has exited, `Esc` closes the recorder. (Operator decision,
  2026-10-30: "Esc goes to the agent, and ah never takes Esc while the
  agent's TUI is in the foreground; the dashboard needs its own key chord".)
- **`keys:close-session-to-dashboard`** (default `F10`), reached as the
  leader followed by it (LRK-AREQ1, §6.0.5), closes the recorder: it stops
  the agent and returns focus to the dashboard, what a double `Esc` did
  before. The leader-mode status row and the command palette name it
  ("F10 Close session"). `keys:focus-dashboard` (`F1`, also behind the leader)
  still switches to the dashboard without stopping the agent.
- **Behind the leader** (§6.0.5; before 2026-11-01 these were bare keys the
  viewer kept): `PgUp`/`PgDn` and `Ctrl+Up`/`Ctrl+Down` (scrolling Agent
  Harbor's scrollback), `Ctrl+Home`/`Ctrl+End`, incremental search
  (`Ctrl+S`, `Ctrl+F`), `Ctrl+Shift+S` (recorded changes), `Ctrl+Shift+Up/Down`
  (snapshot navigation), the instruction overlay key, `?` (the command
  palette), and the view-switcher, follower and Activity-UI toggles. Bare,
  each of them is the agent's. The mouse wheel reaches the agent when it
  tracks the mouse and is the outer terminal's otherwise (LRK-AREQ8). Only
  `keys:inbox-next`/`keys:inbox-prev` act without the leader, while inbox
  navigation is available (LRK-AREQ7). Click-to-open's
  keyboard activation (`keys:activate-current-item`, `Enter`) applies only in
  the post-record viewer; in the live recorder `Enter` is the agent's.

---

## 7. TerminalState — Unified State Machine for Recording and Display

**TerminalState** is the central component that maintains accurate terminal state and snapshot positioning. It contains the single vt100 parser instance and processes all events (PTY data and snapshots) through the unified pipeline in chronological order to ensure consistency between recording and display.

### 7.1 Architecture

```rust
/// A newtype for terminal line indices to prevent accidental assignments
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineIndex(usize);

pub struct TerminalState {
    parser: vt100::Parser,           // Single vt100 parser instance
    snapshots: Vec<LineWithSnapshot>, // Sorted by line index
}

pub struct LineWithSnapshot {
    line: LineIndex,    // Line that was active when snapshot was taken (comes first for sorting)
    snapshot: Snapshot,
}
```

### 7.2 Event Processing

TerminalState processes events in chronological order through the unified pipeline:

- **Data events**: PTY output bytes fed to the vt100 parser, updating terminal state
- **Snapshot events**: Recorded when snapshots occur, associating them with the line that was active at that moment

**Alternate screen.** The parser has one screen. The alternate-screen switches
(private modes `1049`, `1047` and `47`, set with `CSI ? n h` and reset with `CSI ? n l`;
<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-The-Alternate-Screen-Buffer>)
are stripped from the data, as tmux does with `alternate-screen off`, so a
full-screen agent's output stays on that screen and its frames reach the
viewer's scrollback. A switch is recognised wherever the PTY reads cut it:
when a read ends partway through one (`ESC [ ? 104` with the rest in the
next read), those bytes are held back until the next read completes the
switch or shows it is something else. A switch is not ignored, though:

- On a switch to the alternate screen, TerminalState saves the main screen
  (its visible contents and cursor position). A second switch before a
  leave keeps the first saved screen.
- On the leave, it captures the screen's last frame into the frame
  scrollback (so the viewer can still scroll to it), then redraws the saved
  main screen: what the agent drew on the alternate screen is no longer on
  the visible screen, as on a terminal. Only the cursor's visibility stays as
  the agent last set it. A leave without a switch changes nothing.

An agent may draw a transient screen on the alternate screen and its session
on the main screen after leaving it, clearing only from the cursor down: agy
(1.3.5, 1.4.9) draws "Welcome to the Antigravity CLI. You are currently not
signed in." and "Signing in..." (and its sign-in menu when signing in takes a
while, as through the remote LLM proxy) on the alternate screen until its
login is loaded. When the leave was ignored, that interstitial stayed above
agy's signed-in session in the viewer (Host-Home Launch Composition HL19).

**Where the parser follows xterm.** The agents draw for the terminal they
run in, and the cell-diff renderers (Claude Code's fullscreen renderer
writes only the cells that changed since its last frame) leave any cell the
model places differently on the viewer's screen until that cell changes.
The recorder's vt100 parser (the `agent-harbor` branch of the
blocksense-network/vt100-rust fork) follows xterm and tmux here, rather than
upstream vt100, so TerminalState feeds it the program's bytes unchanged,
and every other user of the fork follows them too. That includes each model
that repaints a user's terminal: the headless mirror's model of the pane
(its redraw at an alternate-screen leave), the terminal model a screen
follower is painted from (`ScreenModel`: the session socket's and the REST
server's) and the `ah session attach` viewer's model. None of them rewrites
the bytes of the cases below before the parser or changes the cells' widths
after it (the headless mirror strips only DEC private modes, its
alternate-screen switches among them, before its model):

- **A vertical move ends a pending wrap.** After a character in the last
  column, the cursor waits there for the next one. A cursor up or down
  (`CSI Ps A`, `CSI Ps B`) ends the wait and leaves the cursor in the last
  column of the row it moved to, so the next character is printed there and
  not wrapped onto the row below
  (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>, `CUU`, `CUD`).
- **A character with VS16 is two columns wide.** VARIATION SELECTOR-16
  (U+FE0F) asks for an emoji presentation, and a character with it takes the
  width the viewer lays out the line with (`unicode-width`): two columns
  when Unicode defines the pair as an emoji presentation sequence
  (<https://www.unicode.org/Public/UCD/latest/ucd/emoji/emoji-variation-sequences.txt>),
  as for `⚠️`, `✔️`, `©️`, `#️` or `™️`, and one column otherwise, as for
  `a` U+FE0F. tmux and Claude Code also count `⚠️`, `✔️` and `©️` two
  columns wide. tmux 3.6 makes `a` U+FE0F two columns wide too; the parser
  deliberately keeps it one column, because the viewer draws the line with
  ratatui, which measures it with `unicode-width` as one column, so a wide
  cell there would put the rest of the viewer's line one column left of
  where the agent drew it. When the selector makes the character two columns wide, the parser
  makes its cell a real wide cell, as for any other wide character: the
  next cell becomes its wide continuation, over whatever it held (the other
  half of a wide character that started there is cleared), and the cursor
  moves past it. Text taken from the screen has the character once, with no
  blank after it, and the viewer draws it with its selector over both
  columns. When the program later writes over the second column, the
  parser clears the character, as it does any wide character whose second
  column is written over and as tmux does, and the viewer draws a blank for
  it. A character in the last column has no second column: it stays one
  column wide, drawn without its selector, and, as in tmux, the cursor
  stays on it instead of waiting to wrap, so the next character is printed
  over it. A selector that reaches it from the first column of the row
  below, after that row wrapped, leaves the cursor where it is.
- **An emoji cluster is one cell.** An emoji ZWJ sequence (`❤️‍🔥`,
  `👨‍👩‍👧`, `🏳️‍🌈`), an emoji with a skin-tone modifier (`👍🏽`) and a flag
  (two regional indicators, `🇧🇬`) are each one extended grapheme cluster
  (<https://www.unicode.org/reports/tr29/#Grapheme_Cluster_Boundaries>), and
  `unicode-width` measures each as a whole, two columns wide, as tmux 3.6a
  lays it out. Their later characters are not zero-width, but when one joins
  the cluster in the cell before the cursor on the cursor's row (the
  character after a ZWJ, an emoji modifier or a regional indicator), the
  parser appends it to that cell instead of giving it a cell of its own. It
  joins only when UAX #29 makes the result one grapheme that
  `unicode-width` measures at most two columns wide; that holds for a ZWJ
  between letters of other scripts too (a Devanagari conjunct with a ZWJ
  becomes one cell, two columns wide, as ratatui lays it out). A character
  that reaches column 0 of a row below a wrapped one is printed there, as in
  tmux, and does not join the last cell of the row above. A cell the
  cluster makes two columns wide becomes a wide cell as a character with
  VS16 does, in the last column included. The viewer draws a wide cell
  holding more than one character whole, without a ZWJ it ends with, which
  ratatui lays out as one grapheme two columns wide; in the agent's last
  column, or when `unicode-width` does not measure the contents two columns
  wide, it draws the first character only.
  Where tmux 3.6a differs from `unicode-width` and UAX #29, the parser keeps
  to them, for the reason given for `a` U+FE0F: characters that UAX #29
  does not join keep their cells (`a` ZWJ `b`, as in tmux; tmux joins `デ`
  ZWJ `デ`, two columns there and four here), and so do the characters of a
  cluster `unicode-width` measures wider than two columns, which ratatui
  lays out that wide too (`❤` ZWJ `🔥` without VS16 is three columns, one in
  tmux; a third regional indicator is a lone one, one more column, none in
  tmux). A combining mark before VS16 (`⚠` U+0301 U+FE0F) leaves the
  character one column wide, as `unicode-width` counts it; tmux makes it
  two. A cell holds at most 21 bytes of UTF-8, so a longer cluster (a family
  of four, 25 bytes) is split into two wide cells, four columns (two in
  tmux), and the ZWJ between them, which the first cell has no room for, is
  dropped. The join depends only on where the cursor is, as in tmux, so a
  program can leave two cells that would join apart (it writes the second
  one first, or they sit on either side of a wrapped row's end), and tmux
  3.6a keeps them apart too. The parser's formatted contents (a full
  redraw, a row and a diff, which snapshots, repaints and the viewer's
  lines are made of) never print the second cell right after the first,
  so replayed into the parser or into tmux 3.6a they rebuild such a
  screen. They erase the first, print the second, then print the first
  again. When the second ends in the last column, the cursor must still
  wait to wrap after it, for the next row's first character to wrap the
  row. In a full redraw and a diff the first is printed after all the
  rows, and a cursor left waiting there is reached from the last cell of a
  row above and line feeds, as for an empty last cell; only with no such
  row above is the cursor saved and restored around the first. A row
  formatted on its own saves and restores the cursor around the first.
  The parser restores a saved cursor past the end of the row, but tmux
  restores it into the last column, so those two cases are rebuilt
  exactly only in the parser. A row's first cell that would join the last
  cell of the wrapped row above is printed after a space and a backspace
  that wrap the row, not right after that cell. A cell in the last column
  whose contents are two columns wide (a cluster completed there, or a
  character with VS16) holds the cursor on it when printed, so printing it
  cannot leave the cursor waiting to wrap after it. When its row is
  wrapped, a full redraw and a diff print a space there first, which leaves
  the cursor waiting for the next row's first character to wrap the row,
  and print the cell again after all the rows. When the cell would join
  the cell before it, the cells it would join are erased first and printed
  again after it, as above. A cursor waiting to wrap on that row is reached
  from the last cell of a row above and line feeds; only with no such row
  above is a space printed there and the cursor saved and restored around
  the cell printed again. A row formatted on its own saves and restores the
  cursor around the cell printed again too. Only the parser restores the
  saved cursor past the end of the row, so tmux 3.6a rebuilds the wrapped
  row from the space, the wrap and the cell printed again, but not those
  two cases. Where a row formatted on its own moves back along the row,
  to print a cell apart from the cells it would join or to print such a
  cell again, it moves with CHA (`CSI Ps G`), which keeps the row the
  cursor is on, so the row can be printed on any row, as the
  terminal snapshot does with each held line
  (`issues/2026-11-10-a-terminal-snapshot-replays-an-emoji-cell-kept-apart-onto-its-first-row.org`).
- **IND and NEL move down a row.** IND (`ESC D`) moves the cursor down one
  row in its column and scrolls the scroll region at its bottom margin, as
  LF does; NEL (`ESC E`) is a carriage return and an IND
  (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>, `IND`,
  `NEL`). After a character in the last column, IND keeps the cursor
  waiting to wrap, as LF, `VPA` and RI do, so the next character wraps onto
  the row below the one IND moved to; NEL's carriage return ends the wait.
  tmux 3.6a does the same. `VPR` (`CSI Ps e`) and `HPR` (`CSI Ps a`) are
  left ignored: xterm defines them, but tmux 3.6a ignores both, and the
  parser follows tmux there.
- **A screen one row high wraps into its scrollback.** A character that
  wraps past the last column of a screen one row high (a pane shrunk to one
  row) scrolls that row into the scrollback and is printed in the first
  column, as tmux 3.6a does: in a 10x1 pane, `abcdefghijKLMNOPQRSTuv`
  leaves `uv` on the screen and two rows of history that `capture-pane -J`
  joins into the whole line. The row in the scrollback is marked as wrapped
  when the character wrapped it, as on a taller screen. A wide character
  that does not fit after an empty last column moves to the next row
  without wrapping the row it left, as upstream vt100 does at any height;
  tmux joins those two rows (`abcdefghi` then `中` comes back from
  `capture-pane -J` as one line). Upstream vt100 panics on the wrap in a
  screen one row high, in release builds too. The viewer parses
  each line again in a parser one row high, at least as wide as the line
  was formatted at, so a line never wraps in it: a line of the frame
  scrollback keeps the width the agent's terminal had when it was captured
  (`issues/2026-11-09-the-session-viewers-line-parser-panics-on-a-row-wider-than-1000-columns.org`).
  A snapshot of the terminal replayed into a parser as wide as the
  terminal is now (`TerminalState::snapshot_formatted`, which seeds the
  native session viewer and the tool-execution follower pane) has one row
  per held line, so it cuts such a line to the width now, as the viewer
  draws it: the line is parsed again at its own width and only its first
  columns are formatted, without a wide character whose second column
  falls past the cut
  (`issues/2026-11-09-the-terminal-snapshot-replays-wrap-a-frame-scrollback-line-wider-than-the-terminal-now.org`).
  Each line of the snapshot ends with an SGR reset, so the colours a line
  ends in, at a cut or in its last column, do not carry into the next line.

**Alternate screen in the headless mirror.** With `--no-viewer` the
recorder mirrors the agent's output to its own terminal (normally a tmux
pane) and strips the switches from it too, together with the mouse-tracking
modes (`9`, `1000`–`1016`). The reason is the pane's, and it holds there: a
pane that tmux keeps on its main screen keeps its history, so copy-mode has
the agent's earlier frames to show, and `#{alternate_on}` stays 0, so a
wheel scroll enters copy-mode (even in a dead pane) rather than being sent to
the application as cursor keys. Passing the switches through would give up
both for every full-screen agent, so the mirror emulates them instead, as
TerminalState does:

- It keeps its own model of the pane: a parser fed exactly the bytes it
  writes, resized with the agent's PTY. On a switch to the alternate screen
  it saves the model's main screen; a second switch before a leave keeps the
  first.
- On the leave it writes, in the leave's place in the stream, the bytes that
  redraw the saved screen (its contents, cursor position and attributes;
  the cursor's visibility stays as the agent last set it), so what the agent
  drew on the alternate screen is no longer on the pane and its next output
  lands where it expects. The redraw starts by homing the cursor and erasing
  the screen (`CSI H CSI J`), which tmux, with its default `scroll-on-clear`,
  first scrolls into the pane's history: the alternate screen's last frame
  stays reachable in copy-mode, as the viewer keeps it in its frame
  scrollback. A leave without a switch writes nothing.

The model starts as a blank screen when the recorder starts, as the pane the
launch opens does. In a terminal that already showed something, the redraw
replaces that with the agent's own main screen (under tmux the earlier
content is in the pane's history).

When the agent has ended, the recorder leaves the pane fit for a dead pane:
it leaves the alternate screen (in case the agent was killed on it), turns
mouse tracking off, resets the scrolling region, and, when the agent drew
full-screen frames, writes the captured frames again so the pane's main
screen has them to scroll.

All of this is for a terminal. When the recorder's stdout is not one (a pipe
or a file, such as a one-shot launch's caller reads), there is no pane: the
mirror writes the agent's bytes unchanged, switches included, and nothing is
written after the agent has ended
([CLI/direct-launchers.md](CLI/direct-launchers.md) § "One-shot launches end
after the answer").

The headless overlay (`--overlay-key`, default F2) is terminal handling too:
it switches the recorder's terminal to the alternate screen, turns mouse
capture on and draws the session viewer there. With stdin a terminal and
stdout not one (`ah claude --no-viewer > out`), the recorder still reads the
keys from stdin and writes them to the agent, but the overlay key does
nothing special: it reaches the agent like any other key, nothing is drawn
and no terminal mode is written to stdout, which keeps only the agent's
bytes. The key is forwarded rather than swallowed because there is no
overlay to open there, and a key that is silently eaten is indistinguishable
from a dropped one. Verified by
`overlay_key_reaches_the_agent_when_stdout_is_not_a_terminal`
(`crates/ah-command-trace-e2e-tests/tests/host_home_credential_capture.rs`).

### 7.3 Key Methods

- **`process_data(bytes)`**: Feeds PTY output through the vt100 parser, updating terminal state
- **`record_snapshot(snapshot)`**: Associates a snapshot with the current active line (cursor position)
- **`line_count()`**: Returns current number of lines in terminal
- **`line_content(line_idx)`**: Returns ANSI-formatted content of a specific line
- **`has_snapshot_at_line(line_idx)`**: Returns true if the line has an associated snapshot (uses binary search on sorted snapshots)
- **`get_snapshot_for_line(line_idx)`**: Returns the snapshot associated with a line (if any, uses binary search on sorted snapshots)
- **`last_snapshot_before_line(line_idx)`**: Returns the last snapshot that occurred before the given line index (uses binary search with partition_point)
- **`next_snapshot_after_line(line_idx)`**: Returns the first snapshot that occurred after the given line index (uses binary search with partition_point)

### 7.4 Usage in Different Contexts

#### Live Recording

```rust
// The agent's terminal is the viewer's width, and its height but the status bar's row
let effective_rows = rows - 1;
let mut recording_state = TerminalState::new(effective_rows, cols);

// As PTY data arrives through the unified pipeline
recording_state.process_data(pty_bytes);

// When snapshots are created via IPC (after draining buffers)
recording_state.record_snapshot(snapshot);

// Viewer queries for rendering: the agent's lines, edge to edge
for line_idx in 0..recording_state.line_count() {
    let content = recording_state.line_content(line_idx);
    // Render line
}
```

#### Replay from AHR File

Replay uses the same unified pipeline as live recording, but sources events from the stored AHR file instead of live PTY/IPC input:

```rust
// The terminal has the recorded size
let mut recording_state = TerminalState::new(recorded_rows, recorded_cols);

// Replay all events from AHR file through the same pipeline as recording
// Events are processed in chronological order: TerminalState first, then viewer
for event in ahr_events {
    match event {
        Data { bytes, .. } => recording_state.process_data(bytes),
        Snapshot { snapshot, .. } => recording_state.record_snapshot(snapshot),
        Resize { cols, rows, .. } => recording_state.resize(cols, rows),
    }
}

// Viewer queries the TerminalState for display and snapshot information
// This ensures identical behavior between live recording and replay
```

#### Branch-Points Generation

```rust
// Same replay process as above, then:
let mut result = Vec::new();
for line_idx in 0..recording_state.line_count() {
    result.push(InterleavedItem::Line(recording_state.line_content(line_idx)));
    if let Some(snapshot) = recording_state.get_snapshot_for_line(line_idx) {
        result.push(InterleavedItem::Snapshot(snapshot));
    }
}
```

### 7.5 Algorithm Deep Dive

The core algorithm ensures that terminal output data and snapshots are received over IPC, ordered by time in a best-effort way (with buffer draining for snapshots), and processed in the same order by the AHR file writer, then by TerminalState, and finally by the viewer.

**Key insight**: Terminal lines are not immutable - they can be overwritten by subsequent output (especially with carriage returns `\r`). A snapshot taken at byte position X may end up associated with different content after more output arrives.

**Solution**: Process all events (PTY data and snapshots) in the exact chronological order they occurred through a single vt100 parser instance. When a snapshot is recorded, capture which line was currently active (cursor position) in the vt100 model. This association remains valid even if the line content changes later, because we're tracking the line index that was active at snapshot time.

**Unified pipeline flow**:

1. PTY bytes and IPC snapshots arrive → ordered with buffer draining for snapshots
2. Events processed chronologically through TerminalState (vt100 parser)
3. Same events also processed by AHR writer for persistent storage
4. Viewer renders from TerminalState for real-time display

**Live recording flow**:

1. PTY bytes arrive asynchronously from child process
2. Snapshot notifications arrive via IPC from external commands
3. When snapshot received: drain all pending PTY data buffers first
4. Process events in chronological order: TerminalState → AHR writer → viewer
5. Viewer renders from TerminalState with correct colors and moment positions

**Replay flow**:

1. Start with fresh TerminalState at recorded dimensions
2. Source events from AHR file instead of live PTY/IPC input
3. Process events through the same unified pipeline as live recording: TerminalState (vt100 parser) → viewer
4. Final state contains accurate line-to-snapshot associations identical to live recording
5. Viewer renders using TerminalState, ensuring identical display behavior

This approach ensures that snapshot positioning reflects the actual terminal state at capture time, with consistency between recording and display through the single vt100 parser instance.

### 7.6 Correctness Guarantees

- **Single vt100 parser**: Only one parser instance ensures consistency between recording and display
- **Chronological processing**: Events processed in exact order they occurred
- **vt100 accuracy**: Terminal state reflects actual program output interpretation
- **Snapshot timing**: Snapshots associated with the line active at capture time
- **Unified pipeline**: Same events processed by recording, storage, and display components

### 7.7 Line Numbering and the Scrollback Cap

> **Memory bound.** The scrollback cap is one of the bounds that keep a
> recorder's memory from growing with the output it reads
> ([Process-Memory-Bounds.md](Process-Memory-Bounds.md), PMB-AREQ1,
> operator 2026-11-23); the terminal parser also limits the payload it
> keeps for one OSC sequence. Should a recorder still exceed its memory cap,
> its memory guard stops it cleanly through the `SIGTERM` path, which stops
> the agent and keeps the recording (PMB-AREQ2, PMB-AREQ3).

`TerminalState` keeps a bounded scrollback above the screen (10,000 lines in
the live recorder, `LIVE_SCROLLBACK_LINES`). Once it is full, every new line
drops the oldest one off the top, so the number of lines **held** stops growing
while the session keeps producing output. Lines therefore have two numberings:

- the **absolute** `LineIndex`, counting every line the session has output
  since the terminal was created; it never shifts, and moments (§6.0.1) are
  anchored to it;
- the **in-memory** `InMemoryLineIndex`, counting from the oldest line still
  held. An absolute index is the in-memory index plus the number of lines that
  have dropped off the top; an absolute line older than the oldest held one has
  no content.

The cap bounds the recorder's memory, not only its line count. The parser keeps
every cell of a held line with its attributes, a few kilobytes per line at a
wide terminal: under the former cap of 1,000,000 lines a session printing 500
lines a second grew by about a gigabyte in seven minutes, toward several
gigabytes per session. At 10,000 lines what the cap holds is tens of megabytes.
The same cap holds wherever a live session is held in memory for as long as it
runs: the live recorder, the scrollback it prints when the agent exits (so a
dead pane scrolls back through the last 10,000 lines), and a viewer following
or sharing a session. The follower recording RPCs replay with it too (below),
so a follower agrees with the leader on which lines are held.

The lines that drop off are not lost: the recording keeps every byte of output.
A replay that shows or prints a finished recording (the replay viewer,
`ah agent replay --fast`, the LLM traffic view's Terminal tab, branch points,
the session's terminal logs) holds up to 1,000,000 lines,
`REPLAY_SCROLLBACK_LINES`: it runs on demand and ends when its output is
produced, so it can afford the larger cap, and it is where a long session's
older output is read. The absolute numbering does not depend on the cap, so a
moment has the same line in every replay as in the live recorder.

The frames a full-screen agent leaves in the frame scrollback (7.2, "Alternate
screen") are lines above the screen too, and the same cap holds them together
with the scrollback. Frames are captured only while the scrollback is empty, so
every frame line is older than every scrollback line: frame lines come first in
the absolute numbering, and when frame lines and scrollback together pass the
cap the oldest frame lines are discarded first. They count among the lines
that have dropped off the top, so only the oldest lines are ever discarded and
no held line's absolute index shifts.

A full reset (RIS, `ESC c`) clears the screen the agent sees, as it does on a
terminal, but not what the recording holds. The lines above the screen and the
screen's rows at the moment of the reset stay held at their absolute indices,
the lines that had already dropped off the top stay counted, and the first line
after the reset is numbered after the last line before it, so the absolute
numbering keeps growing across any number of resets. The kept lines join the
frame scrollback: the reset leaves the scrollback empty, so they are older than
every line that follows, and they count toward the cap like any held line, the
oldest discarded first. A moment recorded before a reset therefore finds its
own line, or once the cap has discarded that line is reported as no longer
held, as for any line past the cap. The screen's rows are kept as they stand,
blank ones included, without the compaction a full-screen redraw's frame gets.
A reset is recognised exactly where the terminal parser performs one: `ESC c`
cut between two PTY reads is a reset, and so is `ESC c` after an `ESC` that
ended a sequence or a string, while a `c` inside an OSC, DCS or APC string,
ending another sequence (`CSI c`, `ESC # c`), or after `CAN`, `SUB` or an
8-bit CSI is not. A frame the agent draws after a reset is captured as usual,
whether or not it shares a PTY read with the reset. A reset also returns the
terminal to its main screen, so a later leave of the alternate screen does not
redraw the main screen saved before the reset. The modes the terminal parser
tracks (the mouse tracking mode, bracketed paste, application cursor keys) are
reset with it; the ones the recorder tracks itself (the mouse encodings, focus
reporting, the cursor shape) keep their last setting.

The SessionViewer works in the absolute numbering end to end: its scroll
position, the window it renders, the moment it lands on and the click-to-open
line map are all absolute, and only `TerminalState`
converts to in-memory indices when it reads a line's content. The window may
start no earlier than the oldest held line (`Home` lands there) and ends at the
newest line. Selecting a moment whose line has dropped off the top lands the
window on the oldest held line, with the instructions box at the bottom as
for any moment; no branch-point line is drawn, because the line it would mark
is gone. Such a jump never lands silently:
the status row shows "this moment's output is no longer held; showing the
oldest line kept" at its left edge, in the warning style of the relay notice
and after it, separated by a middle dot, when both are up. The notice is
transient, like the exit confirmation: the next key clears it, wherever
that key goes (a viewer command, the instruction overlay and its `Esc`, or the
agent), as does a wheel scroll; the next moment jump shows it again only if
that moment has dropped off too. Reaching the cap therefore only discards the oldest lines: the
viewer keeps following the agent's screen, scrolling and `End` keep working,
and input that reaches the agent shows on screen for the life of the session.

Replay for `branch-points` (3) follows the same rule: it replays the
recording through a `TerminalState` with the replay cap, walks the
held lines in the absolute numbering, and prints each moment immediately
before the line it was recorded at, so a moment recorded after the cap is
printed next to its own line's text. A moment whose line has dropped off the
top is not lost: it is printed before the oldest held line, ahead of every
line, in recording order, and its `line` field in the JSON, Markdown and CSV
output still reports the absolute line it was recorded at (1-based in
Markdown and CSV).

The follower recording RPCs (Session-Sharing M13) follow it too. They replay
the recording with the live recorder's cap, and a moment's `terminalLine` in
the `recording/moments` index and in a `recording/seek` response is its
absolute line. The seek's `grid` holds the lines the replay still holds,
oldest to newest, and its `firstLineIndex` is the absolute index of `grid[0]`:
0 below the cap, the number of lines that have dropped off the top past it.
Absolute line `n` is therefore `grid[n - firstLineIndex]`, and a moment whose
`terminalLine` is below `firstLineIndex` has dropped off and is not in the
grid. A response from a server that predates the field omits it, and a client
reads that as 0.

---

## 8. Snapshot IPC

The recorder provides an IPC interface for receiving snapshot notifications from external commands, primarily `ah agent fs snapshot`. When a filesystem snapshot is taken during recording, the snapshot command notifies the recorder, which writes a `REC_SNAPSHOT` record to the `.ahr` file.

- **Transport:**
  - Unix: a Unix domain socket at
    `<socket-base>/rec-<random>/recorder.sock`. `AH_SOCKET_DIR` selects the
    preferred socket base; otherwise Agent Harbor uses the platform runtime or
    temporary directory. The complete path, including the randomized directory,
    is measured as raw pathname bytes against a conservative 100-byte portable
    bound. When the preferred complete path would reach that bound, the
    allocator creates the private directory directly beneath canonical `/tmp`.
  - Windows: a named pipe derived by `ah-ipc` from the same unique logical
    endpoint path.

  The recorder publishes the selected endpoint in
  `AH_RECORDER_IPC_SOCKET`. On Unix, the randomized directory is mode `0700`
  and the bound socket is mode `0600`. Every component of the selected absolute
  base is inspected without following its final directory entry: components
  must be directories owned by root or the effective user, and group- or
  world-writable components must be sticky. A user-owned final base is
  tightened to `0700` unless it is itself a shared sticky directory such as
  `/tmp`. Current-directory components are normalized away, parent-directory
  components and symlinks are rejected, and a concurrently created component
  is validated before use. These checks treat root and processes with the same
  effective user ID as trusted. The scoped directory remains alive for the IPC
  server's lifetime and is removed during recorder cleanup.

- **Protocol:** Little endian length-prefixed raw binary SSZ with tagged unions.

**Integration with `ah agent fs snapshot`:**

When `ah agent fs snapshot` creates a filesystem snapshot during a recorded session, it:

1. Detects the active recording session (via environment variable or session metadata)
2. Creates the filesystem snapshot through the selected provider
3. Notifies the recorder via IPC with `SnapshotTaken`, naming the provider's snapshot id; a
   recorder that cannot decode `SnapshotTaken` is sent the older `Snapshot`
4. Returns the snapshot information

The recorder, on the notification:

1. Records the current PTY byte offset
2. Writes a `REC_SNAPSHOT` record with the snapshot's label to the `.ahr` file
3. **Ensures the write is durable** (fsync if necessary)
4. Answers with the offset and the time

**Synchronization guarantee:** a `REC_SNAPSHOT` record is written only for a snapshot that
already exists, and its anchor is taken after the capture, so the filesystem state it names is never later than
its anchor. The notification is best-effort: when it fails, the command warns and the snapshot
exists with no `REC_SNAPSHOT` record, so no moment of the recording resolves to it.

**Request**

- `Snapshot`
  - `snapshot_id`: uint64 - ID of the filesystem snapshot that was created
  - `label`: string (optional) - human-readable label for this snapshot
- `SnapshotTaken` (appended after every earlier request) - a snapshot the snapshot service took
  - `snapshot_id`: uint64 - the recorder's snapshot id, `0` when the recorder numbers it
  - `label`: string - the snapshot label
  - `provider_snapshot_id`: string - the provider's snapshot id (`SnapshotRef::id`)
  - `reclaimable_bytes`: uint64 (optional) - the bytes held only by this snapshot
    ([OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md))
- `DeepResearchCompleted` (appended after every earlier request, so their union
  selectors are unchanged) - a deep-research run inside the recorded session
  (`ah ask --deep-research`) produced a brief
  ([Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) item 6, "Deep
  research briefs")
  - `provider`: tagged enum - the research provider
  - `brief_id`: string - `hex(SHA256("ah-badge-brief-v1:" || brief))`; the
    server answers an error, and the recorder never sees the request, unless it
    is 64 lowercase hex characters
  - `completed_at`: uint64 - Unix seconds at which the brief completed

  The recorder appends a `SessionDeepResearchCompleted` session event under its
  own session id to the `.ahr` file and forwards it to the daemon, then answers
  success; a recording without a session id answers an error.

**Response**

- `SnapshotStatus`
  - `success`: bool
  - `id`: uint64 - snapshot ID (echoed from request)
  - `anchor_byte`: uint64 - PTY byte offset at snapshot time
  - `ts_ns`: uint64 - timestamp when snapshot was recorded

This is a tagged union, with the `success` field acting as a discriminator. In case of failures, `success = false`, `err = "string"`.

---

## 9. SSE Event Streaming IPC

The recorder provides an optional IPC mechanism for streaming SSE-like events to parent processes, enabling real-time task monitoring in both local and remote modes. This provides a unified event streaming interface that mirrors the REST API's SSE endpoint.

- **Transport:** Unnamed pipe (inherited file descriptor passed via `--events-pipe-fd`)
- **Protocol:** Length-prefixed SSZ-encoded events, sharing the same type/schema as the JSON events sent through the REST API SSE mechanism

**Usage Pattern:**

When launched by the TUI or CLI for task monitoring:

1. Parent process creates an unnamed pipe using `interprocess::unnamed_pipe::tokio::pipe()`
2. Parent passes the sender file descriptor to child via `--events-pipe-fd <FD>`
3. Child establishes `Sender` from the inherited file descriptor
4. Child streams SSZ-encoded events to parent as agent activity occurs
5. Parent receives events via `Receiver`, decodes them, and forwards them to TUI for display

**Event Types:**

The recorder emits events matching the REST API SSE taxonomy (see REST-Service/API.md), but encoded in SSZ format for efficient binary transport:

```rust
// SSZ-encoded equivalent of JSON events
{ type: "status", status: "running", ts: "2024-01-01T12:00:00.000Z" }
{ type: "log", level: "info", message: "Agent started", ts: "2024-01-01T12:00:01.000Z" }
{ type: "thought", content: "Analyzing codebase structure", ts: "2024-01-01T12:00:02.000Z" }
{ type: "tool_start", name: "search_codebase", args: ["pattern"], ts: "2024-01-01T12:00:03.000Z" }
{ type: "tool_output", name: "search_codebase", output: "Found 42 matches", ts: "2024-01-01T12:00:04.000Z" }
{ type: "file_edit", path: "src/main.rs", lines_added: 5, lines_removed: 2, ts: "2024-01-01T12:00:05.000Z" }
```

**Integration with TUI:**

- **Local Mode**: TUI launches `ah agent record` with `--events-pipe-fd`, receives SSZ-encoded events via pipe, decodes them, and displays in task cards
- **Remote Mode**: TUI connects to REST API SSE endpoint, receives JSON-encoded events, and displays in task cards
- **Unified Display**: Same activity display logic processes events from either source after decoding to internal format

**Implementation Notes:**

- Events are SSZ-encoded for efficient binary transport over the pipe (not JSON-encoded like SSE)
- Parent must drain the pipe continuously to prevent blocking the child process
- Pipe is unidirectional (child → parent only)
- Events are sent immediately as agent activity occurs, providing real-time updates
- SSZ decoding in parent process converts binary events to the same internal format as JSON SSE events

---

## 10. Export — Final Interleaving Report

### 10.1 Replay

- Instantiate a `TerminalState` with **large scrollback** (configurable; default 1e6 rows) and initial size from `session.meta.json`.
- Stream through all blocks and all records in chronological order (apply resizes and process data through the vt100 parser).

### 10.2 Collect final lines

- Read the final scrollback + screen rows top→bottom.
- For each row, emit `{ idx, text }`, omitting fully blank tail rows.

### 10.3 Interleave lines with snapshots

- After replaying all events through `TerminalState`, iterate through lines in order.
- For each line, check if it has associated snapshots using `TerminalState::has_snapshot_at_line()`.
- Output formats:
  - **md**: human-friendly table with badges for snapshot rows.
  - **json**: structured array with `{kind:"line"|"snapshot", …}`.
  - **csv**: minimal columns (kind, index/id, ts_ns, text/message/label).

### 10.4 Determinism & edge cases

- Events are processed in chronological order during replay, ensuring deterministic output.
- Multiple snapshots on the same line are preserved in the order they were recorded.

---

## 11. Performance & Resource Targets

- **Write path:** sub-1 ms per REC_DATA on typical 4–16 KiB buffers; Brotli q=4 keeps CPU under 5–10% on modern cores.
- **Viewer latency:** <30 ms frame-to-frame at 60–120 Hz terminal update rates; damage-band hashing limits per-update work to O(screen rows), typically a few dozen.
- **Export time:** ~1–2× wall time of the session data volume (I/O bound); no random seeks required.

---

## 12. Testing Plan

- **Mock agent** that emits deterministic progress lines with heavy `\r` usage and synthetic moments; drives instruction injections programmatically.
- Unit tests for: block header parse/scan, truncated tail recovery, replay idempotence, anchor mapping, export merge.
- Snapshot tests on exporter outputs (md/json/csv) for stable diffs.
- `ah session-file inspect-ahr <ahr_file>` for manually inspecting `.ahr`
  file contents and debugging recording issues. The lower-level
  `tests/tools/inspect_ahr.rs` helper remains available for recorder tests, and
  `just inspect-ahr <ahr_file>` is a compatibility wrapper around the `ah`
  command.
- **Synchronous snapshot write verification test:** Integration test that verifies the `ah agent fs snapshot` command blocks until the `REC_SNAPSHOT` record is written to the AHR file. The test spawns `ah agent record` with a mock agent, triggers snapshot creation via IPC, and immediately after `ah agent fs snapshot` returns, parses the AHR file to verify the snapshot record exists with correct metadata. Test must handle race conditions by ensuring the AHR file is fully flushed before verification.
- **SSE event streaming test:** Integration test that verifies the unnamed pipe IPC mechanism works correctly. Test creates a pipe, launches `ah agent record` with `--events-pipe-fd`, and verifies that SSE-like events are received in real-time as the mock agent produces activity.

---

## 14. Future Extensions

- Lightweight **frame index** footer for faster mid-session random access.
- Streaming **SSE bridge** to external dashboards.
- Translate the agent-specific output to a normalized JSON stream with event types defined by Agent Harbor

---

## 15. Implementation Notes (Rust crates)

- PTY: `portable-pty`
- Terminal model: `vt100`
- TUI: `ratatui`, `crossterm`
- Compression: `brotli` crate
- JSON: `serde`, `serde_json`
- Binary codec: manual LE writes/reads (`byteorder`), or `bincode` for scaffolding during prototyping
- Time: `time` or `quanta` for ns timestamps
- IPC: `interprocess` crate for unnamed pipes and cross-platform handle transfer

---

## 16. Compatibility & Portability

- Linux, macOS, Windows. On Linux and macOS the recorder allocates a PTY and forwards every byte verbatim (full ANSI fidelity, terminal resize support, raw input forwarding). On Windows the recorder falls back to piped-stdio capture because `portable-pty`'s ConPTY backend does not reliably execute headless children — the piped backend captures stdout/stderr byte-for-byte and uses the same `.ahr` writer, session-socket wire format, and follower broadcaster as the PTY path, but does not support PTY resize or raw single-keystroke input. See `Command-Execution-Tracing.md` § "Platform Backends" for the detailed parity matrix and `Windows-E2E-Test-Remaining-Work.md` for the ConPTY follow-up.
- IPC transport: UDS on Linux/macOS, named pipes on Windows (via `ah-ipc`); recorder/follower protocols are transport-agnostic.
- Recording is platform-neutral; replay behaves identically across hosts.
- **Terminal resizing**: When `--cols` and `--rows` are specified, the command attempts to resize the terminal window using xterm-compatible Window Ops escape sequences (`\e[8;<rows>;<cols>t`). This works in xterm, iTerm2, GNOME Terminal, and other VTE-based terminals, but may be disabled in some configurations or unsupported in terminals like tmux, screen, or macOS Terminal. The command will log a warning if the resize attempt doesn't succeed.

---

## 17. Minimal File Format Validator (pseudo-code)

```
loop read header H:
  if H.magic != 'AHRC' or H.version > 1: error
  read H.compressed_len bytes → brotli decode → buffer B
  if decoded len != H.uncompressed_len: error
  parse B as concatenated records; ensure record_count matches
end
```

---

## 18. Deliverables (MVP)

- `ah agent record` with live viewer, IPC for instructions, `.ahr` writer, `.instructions.jsonl` appends
- `ah agent record` with SSE event streaming IPC for real-time task monitoring
- `ah agent replay` producing md/json/csv interleaved report
- `ah agent replay --print-meta` showing meta and quick stats
- `ah agent branch-points` exports the session interleaved outputlines with possible branch points (snapshots)

---

**End of v0.1 spec**
