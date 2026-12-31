# AHR Event Fusion — Correlating Snapshots with Session Events

## Problem

Agent Harbor records sessions using multiple independent observers:

1. **PTY recorder** — captures terminal output byte-by-byte (`RecData`)
2. **LLM API proxy** — intercepts LLM API calls and extracts expected tool
   calls _before_ the agent executes them (earliest signal)
3. **Command trace shim** — intercepts process execution and file writes
   at the syscall level via `LD_PRELOAD`/interpose; detects when the
   side effect is _complete_ and **triggers the snapshot** at that precise
   moment (primary snapshot trigger)
4. **Session file watcher** — parses the agent's native session file (JSONL)
   and emits `SessionFileEvent` entries (tool calls, messages, thinking);
   arrives _asynchronously_ — may be before or after the snapshot
5. **Snapshot provider** — creates the actual filesystem snapshot when
   triggered by the command trace shim (or by agent hooks if supported)

A single agent action (e.g., "write a file") produces observations at
different times from different sources:

```
t0: LLM proxy sees tool_use in API response        → "agent WILL write foo.txt"
t1: Agent starts executing the tool
t2: Command trace shim intercepts write() syscall   → "foo.txt BEING written"
t3: Shim detects file close / process exit          → "side effect COMPLETE"
    → SNAPSHOT TRIGGERED HERE (captures precise filesystem state)
t4: Session watcher sees tool_result in JSONL       → "agent RECORDED the result"
    (t4 may occur before or after t3)
```

The AHR file must fuse these observations into a single coherent timeline
where each snapshot is precisely correlated with the session event that
triggered it. The command trace shim is the primary snapshot trigger
because it knows exactly when the filesystem mutation is complete — this
is the only correct moment to capture the filesystem state.

## Why This Matters

The AHR file is the source of truth for session replay. When a user
navigates to a specific snapshot in the Task Details page, the UI must show:

1. The exact terminal output at that point (from PTY byte offset)
2. The exact conversation state (which messages/tool calls happened so far)
3. The snapshot indicator at the correct line in the terminal TUI

If the snapshot record and session events are not correctly correlated,
the UI would show a filesystem state that doesn't match the conversation
history — e.g., a file exists on disk but the tool call that created it
hasn't appeared in the session timeline yet (or vice versa).

## Design

### Recent Progress: LLM Exchange and Token Usage Capture

The proxy/MITM path now records completed LLM API exchanges as a single
`LlmRequest` event rather than separate request and response events. This
matches the current design decision: a completed exchange is the natural unit
for storing model metadata, request shape, response summary, tool-call
presence, and provider usage.

`LlmRequest` stores token accounting only in an optional `TokenUsage` payload
instead of duplicating top-level `input_tokens` and `output_tokens` mirrors.
`TokenUsage` is intentionally a provider superset:

- OpenAI fields: prompt/completion/input/output/total tokens, cached input
  tokens, input/output audio tokens, output reasoning tokens, and accepted or
  rejected prediction tokens.
- Anthropic fields: input/output tokens, cache creation tokens, cache read
  tokens, ephemeral 5-minute and 1-hour cache creation counters, and server
  tool-use counters such as web-search requests.
- Gemini/Vertex fields: prompt/candidate/total tokens, cached-content tokens,
  thoughts tokens, tool-use prompt tokens, and modality-specific token details
  for prompt/cache/candidate/tool phases.
- Forward compatibility: the raw provider usage object is preserved as JSON so
  new provider counters are not lost before the AHR schema grows first-class
  fields for them.

The raw TLS MITM proxy now emits the provider usage object in
`LlmApiCallData.raw_usage_json` when it sees JSON responses or streaming SSE
chunks with usage payloads. The recorder consumes `LlmApiCall` notifications,
writes AHR `LlmRequest` events, preserves the raw provider usage object, and
populates the exhaustive `TokenUsage` fields for OpenAI, Anthropic, and
Gemini-style responses.

This makes usage-reporting functionality implementable directly on top of AHR
recordings. The preferred path is to translate native session files and
proxy/MITM observations into AHR events, then compute usage reports from the
AHR event stream instead of maintaining separate provider-specific log readers.

Each `LlmRequest` also persists the exactly-once accounting keys the request-capture
layer attaches (provider request id, client idempotency key, and retry lineage; see
[LLM-Request-Capture → Captured Data Model](LLM-Request-Capture.md#captured-data-model))
and the residency decision provenance (`policy_version`, `route_decision_id`). These
let usage derived from the AHR stream reconcile **exactly once** against the
authoritative `usage_ledger`
([Platform-Commercial.md](../platform/specs/Platform-Commercial.md#5-standalone-billing-service-ah-billing))
even when a provider request was retried or replayed: a retry shares the logical-call
id and idempotency key, so it reconciles the same ledger row instead of
double-counting. The proxy's **preflight token-budget gate** (reserve-before-forward,
stream-enforce output caps, reconcile-on-completion) is defined in
[LLM-Request-Capture](LLM-Request-Capture.md#preflight-token-budget-gate-and-exactly-once-egress-accounting);
the AHR events it produces are the durable record of that reservation and its
reconciliation.

### Recent Progress: Transparent MITM Prototype

The monitoring prototype now has a manual smoke harness for real third-party
agents:

```text
just test-mitm-{claude,codex,cursor,gemini,opencode,grok} [mode]
```

Supported modes are:

- `ah`: launch `ah <agent>` under `llm-api-proxy raw-tls-mitm-launch`.
- `mitmproxy-local`: launch through mitmproxy's macOS/Linux local capture mode.
- `mitmproxy-connect`: run mitmproxy as a reverse proxy and redirect
  `connect(2)` to it with the AH command-trace shim.

The harness prints the agent response, the capture artifact directory, and
aggregate plaintext/capture counts. Successful child execution with zero
plaintext capture is now treated as a failed smoke test, so false-positive
"the agent answered" runs are visible immediately.

Current macOS findings:

- OpenCode works through the integrated `ah` + native connect-redirection +
  `llm-api-proxy` path when routed to `opencode.ai`.
- Grok Build is covered by the integrated `ah` + native connect-redirection +
  `llm-api-proxy` path in local no-provider tests. Its production inference
  routes are `cli-chat-proxy.grok.com` and `api.x.ai`; `auth.x.ai` remains
  forward-only.
- Claude Code works through `mitmproxy-local`; the Node shim misses the actual
  LLM request path, and native preload changes Claude auth behavior.
- Codex produces plaintext through the integrated path, but the current
  WebSocket path rejects the MITM certificate and the local account rejects the
  configured `gpt-5.1-codex` model.
- Gemini produces plaintext through the Node connect shim when routed to
  `cloudcode-pa.googleapis.com`, but `llm-api-proxy` still fails forwarding
  the Code Assist `loadCodeAssist` request.
- Cursor now propagates `--model auto` through the AH launcher, but native
  preload still breaks auth and PID-targeted `mitmproxy-local` misses the
  network process when launched through AH.

The main design consequence is that `AHR-Event-Fusion` should treat the LLM
proxy as a pluggable observation source with per-agent transport policy rather
than assuming one universal monitoring mechanism. The production target remains
AH-owned TLS MITM events flowing into `LlmRequest`, but launch policy must choose
between explicit proxying, local transparent capture, Node connect redirection,
or native connect redirection per agent/runtime/version.

### Lazy Snapshot Record Writing

`RecSnapshot` records are NOT written when the snapshot is taken. They are
written when the fusion layer can correlate the snapshot with the session
event that triggered it. This ensures:

- **No back-patching** — records are written once, in the correct timeline
  position. The AHR file is strictly append-only.
- **Streamable** — readers can process the AHR file sequentially without
  seeking backward.
- **Correct ordering** — the snapshot record appears at the right position
  relative to session events in the AHR timeline.

#### Cross-class ordering (RecSnapshot vs. already-written RecData)

The monotonic-ordering rule below governs **session-event vs. session-event**
ordering. A separate question is how a lazily-written `RecSnapshot`/`RecAgentEvent`
orders against **`RecData`** (PTY bytes) that the recorder has already appended by
the time the correlation completes — because `RecData` streams continuously while a
snapshot record waits for correlation. The AHR format resolves this by making
**physical file order independent of logical timeline order across record classes**:

- Record classes (`RecData`, `RecSnapshot`, `RecAgentEvent`) are **not** required to
  be physically interleaved in logical-timeline order. `RecData` is appended as bytes
  arrive; a correlated `RecSnapshot`/`RecAgentEvent` is appended when its correlation
  completes, which may be **after** later `RecData`.
- Every record carries the fields needed to reconstruct the logical timeline
  independent of physical position: a `RecSnapshot` carries `anchor_byte` (its PTY
  offset) and a monotonic logical sequence number, and readers **MUST index by
  `anchor_byte` / logical sequence**, not by physical file offset, when placing
  snapshot indicators relative to terminal bytes.
- The fusion **watermark** bounds the reordering: the fusion layer never emits a
  correlated record whose `anchor_byte` is older than the watermark of records
  already flushed for that class, so a reader can bound how far back an `anchor_byte`
  may point relative to the current `RecData` position.

Conformance (pending-correlation test): a snapshot whose correlation completes only
**after** additional `RecData` (and a later `RecAgentEvent`) have been written MUST
still replay with its indicator at the correct `anchor_byte`; a reader that orders by
`anchor_byte`/logical sequence reconstructs the same timeline regardless of the
physical order the three record classes were appended in.

### Correlation Algorithm

The fusion layer maintains a small buffer of pending items from each source.
It waits until it can pair a snapshot with its corresponding session event
before writing either to the AHR file.

#### Event Pipeline

```
LLM API Proxy                Command Trace Shim           Session File Watcher
     │                              │                              │
     │ ExpectedEvent                │                              │
     │ (tool_use_id,                │                              │
     │  tool_name)                  │                              │
     │                              │                              │
     ▼                              │                              │
┌──────────────────────────────────────────────────────────────────────────┐
│                        EventFusionBuffer                                │
│                                                                         │
│  pending_expected: HashMap<tool_use_id, ExpectedEvent>                 │
│  pending_snapshots: HashMap<tool_use_id, (snapshot_id, pty_offset)>    │
│  pending_session_events: HashMap<tool_use_id, SessionFileEvent>       │
│                                                                         │
│  On ExpectedEvent:                                                      │
│    Store in pending_expected[tool_use_id]                               │
│    (now we know what tool call to expect)                               │
│                                                                         │
│  On ShimComplete(tool_use_id, pty_offset):            ◄── from shim    │
│    TRIGGER SNAPSHOT → snapshot_id = next_snapshot_id++                  │
│    Store in pending_snapshots[tool_use_id]                              │
│    Check if pending_session_events has matching tool_use_id             │
│    If yes → FLUSH (write both snapshot + session event to AHR)         │
│                                                                         │
│  On SessionFileEvent(tool_use_id, ...):               ◄── from watcher │
│    Store in pending_session_events[tool_use_id]                        │
│    Check if pending_snapshots has matching tool_use_id                  │
│    If yes → FLUSH (write both snapshot + session event to AHR)         │
│                                                                         │
│  FLUSH(tool_use_id):                                                    │
│    snapshot = pending_snapshots.remove(tool_use_id)                    │
│    session_event = pending_session_events.remove(tool_use_id)          │
│    expected = pending_expected.remove(tool_use_id)                     │
│    Compute indicator_line from terminal state at snapshot.pty_offset    │
│    Write RecSnapshot { snapshot_id, anchor_byte, indicator_line }      │
│    Write RecAgentEvent { session_event payload }                       │
│    (both records now in correct AHR position)                          │
└──────────────────────────────────────────────────────────────────────────┘
                              │
                              ▼
                         AHR Writer
                    (append-only, no back-patching)
```

The buffer pairs a snapshot with the session event that reports its tool's
result. Per `tool_use_id` it holds at most one `ToolResult` session event and
one snapshot. A `ToolUse` session event (the call, which the agent writes before
the tool runs) is written to AHR at once and never buffered, so it cannot take
the result's slot. After a flush the `tool_use_id` stays known as flushed until
its timeout ([Timeout Handling](#timeout-handling)): a later snapshot for it,
such as the follow-up of a `quiescence: "partial"` snapshot
([Top-Level vs Transitive Executions](#top-level-vs-transitive-executions)), is
written as a further `RecSnapshot` of that execution rather than buffered as a
new pending pair, and a repeated `ToolResult` for it is a duplicate and is
dropped.

#### Inputs

- **Expected events** from LLM proxy: `(event_index, tool_name, tool_use_id)`
  — arrives BEFORE the agent executes the tool. Stored in the buffer so
  the fusion layer knows what to look for.

- **Shim completion signals** from command trace shim: `(tool_use_id, pty_byte_offset)`
  — arrives when the side effect is COMPLETE (process exited, file closed).
  This is the **snapshot trigger** — the fusion layer requests a snapshot
  from the snapshot provider at this exact moment.

- **Session file events** from watcher: `(entry_type, tool_use_id, content)`
  — arrives when the agent writes to its session file. Timing varies by
  agent (some update synchronously, some batch updates).

#### Native Session Ownership Invariant

A recorder MUST NOT treat a native session file as belonging to its child only
because the file appeared or changed after a pre-spawn directory scan. Native
homes may be shared by multiple live agent processes, so that rule can copy one
session's prompts, tool inputs, credentials, or responses into another
session's AHR.

For a local launch, native discovery is fail-closed and requires all of:

1. The file's declared workspace/cwd matches the canonical workspace passed to
   the recorded launch, and one complete native metadata record declares both a
   non-empty native session ID and the creation timestamp. A documented split
   format may instead use an unambiguous, content-and-time-correlated set of
   complete native records. Implementations MUST NOT combine ownership fields
   from unrelated or partial records.
2. The native session declares a creation timestamp within the launch boundary.
   The timestamp may be encoded in a stable native session identifier, as with
   Grok's UUIDv7 session directory, but MUST NOT be synthesized from discovery
   time or a mutable filesystem timestamp. Implementations MUST bound accepted
   future clock skew; an arbitrarily future timestamp is not ownership proof.

   Rules 1 and 2 decide a session. A sub-agent's transcript does not pass
   them: it joins a followed session by lineage. For Claude Code that is
   `<session>/subagents/agent-<id>.jsonl` beside the session's transcript,
   whose records declare `isSidechain: true` and the session's `sessionId`.
   It joins whatever workspace it declares (the agent may have moved into a
   checkout below the launch's) and however long after the launch it starts
   (the agent starts sub-agents for as long as the session runs); one whose
   first record predates the launch is the history of a resumed session and is
   not followed. An agent whose sub-agent declares its parent only inside the
   file (Codex) passes rules 1 and 2 as a session does.

   _Approved 2026-12-07 by ZK (sub-agent lineage rule), relayed by fm-mgr._

3. **Every recording follows its own child's sessions, and each native
   session is followed by one recording** (operator decision, 2026-11-12).
   A shared native home can hold the sessions of several live agents of the
   same workspace at once: `ah implement --loop rigid` runs its reviewers
   concurrently with one agent in one in-place workspace, and two host-home
   launches share `~/.claude`. Rules 1, 2 and 4 cannot tell their new
   sessions apart, so the recorder also asks which process runs each one.
   Each agent's native store declares how it maps a session to the process
   that runs it, beside its session roots (`native_session_process_map`,
   `crates/ah-agents`):
   - **Claude Code**: its live-session registry,
     `<config dir>/sessions/<pid>.json`, which a running Claude Code keeps
     naming its `pid`, the `sessionId` it runs and its process start time,
     and removes when it exits (Fleet-Session-Archive.md §5, "Owned by a
     live process", rule 1, observed in Claude Code 2.1.272 to 2.1.312). An
     entry counts only for a live process this host can check: a reused pid
     (another start time) or an entry of another PID domain names nobody;
   - **Codex** (Linux): the process that holds the rollout open
     (`/proc/<pid>/fd`); Codex keeps its rollout open while it runs (observed
     in 0.154 and 0.162). This map names the child only: recorders hold a
     candidate open too while they check it, so a rollout no process of the
     child holds is unmapped, never another's;
   - **every other agent** (Gemini, Qwen, Copilot, Goose, OpenCode, Grok,
     AntiGravity), and Codex elsewhere: none.

   A session that rules 1, 2 and 4 accept is then **its child's** when the
   map names the recorded agent (the PTY child) or a process it started for
   it, and no other live recording's agent lies between them; **another's**
   when the map names any other live process, or a process of another
   recording's agent that runs inside this recording's (an agent that runs
   `ah review` or `ah agent record` itself: each session belongs to the
   nearest recording), and then it is never forwarded and is not a second
   session of this launch (it is neither ambiguous nor a reason to stop
   forwarding); and **unmapped** when the map names no process (an agent
   without a map, an entry not written yet or already gone, a process this
   host cannot check). Off Unix only the agent's own pid is known, not the
   processes it started, so a process that is not the agent itself names
   nothing there. To place a session between nested recordings, each
   recording writes its own pid into the lease file it holds when it takes
   the lease, and its agent's pid once it has started the agent. While
   another live recording of the tuple names no agent yet, no session is
   taken as the child's if that recording's recorder is this recording's
   agent or a process it started (a nested recording, whose agent will be
   this agent's descendant), for as long as it lives. A recording whose
   recorder is any other process (an outer recording, a sibling) cannot own a
   session between this recording and its agent, so it is passed over at
   once. A lease that names neither a recorder nor an agent (an older
   recorder, or the instant of a rewrite) is read as a recording still
   starting for at most 30 s after this recording first sees that lease
   unnamed; past that, the lease is taken to belong to a recording that will
   never name its agent, and is passed over. The first-seen time is dropped
   whenever the lease reads unheld or named, so a recording that later holds
   the same lease gets a fresh grace. The recorder
   reads the map on every discovery pass from launch on, and keeps what it
   learnt: a session once named for a process of its child stays its
   child's after that process exits, and one once named for another process
   stays another's.

   An unmapped session may be followed only by a recording that has been
   alone on its `(native session root, agent, canonical workspace)` tuple
   since it started, so that a session no map names is still followed by
   one recording at most. Before spawning the child, the recorder takes,
   for every such tuple it will inspect:
   - the tuple's **exclusive advisory lease**, when no other recording holds
     it. It is then the tuple's **first recording**, and follows unmapped
     sessions while no other recording has joined the tuple since its
     launch;
   - otherwise, for an agent that declares a session map, a **companion
     lease**: a lock file of its own beside the tuple's lease, which it holds
     exclusively for its lifetime. It follows only its child's sessions,
     never an unmapped one. A first recording reads the companion leases on
     every discovery pass before it takes an unmapped session: once a
     companion lease has existed since its launch, it takes only its
     child's, as a companion does. Companion leases are not removed by their
     recorders; a recording that takes the tuple's lease removes those no
     one holds and that have been unchanged for a minute, which belong to
     recordings that ended before it started (a younger one may be a
     companion's that has not locked it yet);
   - for an agent without a session map, nothing: the tuple's lease is held,
     the recorder cannot tell its child's sessions from the holder's, and it
     runs without native ingestion, as before. Its classes that only the
     transcript would report are unobservable
     (Session-Activity-States.md § Where the state is computed and how it
     travels).

   So no recording of an agent that declares a session map loses its
   transcript to another recording, and no native session is forwarded by
   two recordings: the map names one process, two recordings' children are
   disjoint process trees, and an unmapped session is followed only by the
   one recording that was alone when it appeared. Every session a recording
   follows is listed once, under that recording, in the ledger that
   `ah session import --upload` skips (Fleet-Session-Archive.md §3,
   "Exclusions"), so none is uploaded twice either. A concurrent launch
   against different workspaces, or the same workspace with distinct
   isolated native homes, takes another tuple's lease and is unaffected.

   **Each attribution decision is recorded in the AHR** (operator decision,
   2026-11-13), so that an audit can tell which native session a recording
   followed and why. The recording writes a `SessionActivityObservation`
   named `session.native.attribution` for every main session that rules 1, 2
   and 4 accept and this rule then follows or leaves out. It writes one per
   session and verdict, when the verdict is first taken. The payload is:

   ```json
   {
     "native_session_id": "2f0c…",
     "transcript": "/home/u/.claude/projects/-work/2f0c….jsonl",
     "followed": true,
     "reason": "own"
   }
   ```

   | `reason`         | `followed` | When                                                                                                                                                                                |
   | ---------------- | ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
   | `own`            | true       | the session map names this recording's agent, or a process it started, and this recording is the tuple's first (the session a Claude Code agent goes on in after `/clear` included) |
   | `joined`         | true       | the map names this recording's agent, and this recording joined the tuple as a companion                                                                                            |
   | `unmapped-alone` | true       | no map names a process, and this recording is the tuple's first and alone on it since its launch                                                                                    |
   | `resumed`        | true       | the session the launch names or continues (rule 4), followed as rule 3 allows                                                                                                       |
   | `another`        | false      | the map names another process, or a process of another recording's agent nested in this one's                                                                                       |
   | `unknown`        | false      | no map names a process, and this recording may not follow an unmapped session: it is a companion, or a first recording that a companion has joined                                  |

   A recording that runs without native ingestion because its agent declares
   no session map and another recording holds its tuple writes one such event
   with `native_session_id` and `transcript` null, `followed: false` and
   `reason: "unknown"`. A sub-agent's transcript joins its session by lineage
   and gets no event of its own. The event is written to the AHR only, as the
   ledger projection is (Session-Activity-States.md T10).

   The leases are Agent Harbor state and are never written into the native
   home: with `--home-isolation host` that home is the caller's own (Agent
   Harbor writes nothing under it; Credentials-Management.md § "Stored
   accounts with the host HOME"). They are lock files in one per-user
   directory that no environment variable moves, so recorders with
   different `AH_HOME`s, state roots, `TMPDIR`s or build channels still
   meet there (the native home they guard is shared by every channel;
   Local-State-Channels.md § "State roots"):
   - macOS: `ah-native-session-leases/` in the per-user temporary directory
     `confstr(_CS_DARWIN_USER_TEMP_DIR)` reports (`/var/folders/…/T/`), which
     the system creates for that user alone;
   - other Unix: `/tmp/ah-native-session-leases-<euid>/`, created `0700`. A
     symlink there, or a directory another account owns, is refused and the
     launch fails before spawn. There is no fallback location: any location
     the user could compute instead, the other account could create first
     too, and one that only some recorders use would not exclude the others;
   - Windows: `<FOLDERID_LocalAppData>\ah-native-session-leases\`.

   The tuple's lease file is named by a digest of the agent, the root's
   canonical path and the canonical workspace, and a companion lease by the
   same digest and a name of its own (`<lease>.companion-<id>.lock`). The root is keyed by path rather than filesystem
   identity because it may not exist yet: a launch before the agent first
   creates it and a launch after must contend on one lease. Lease files are
   not removed on release, since removing a lock file races with the next
   locker; the one exception is a first recording removing the companion
   leases no one holds, each while it holds that file's lock. Temporary-directory cleaners remove files by age
   (`systemd-tmpfiles` at 10 days by default for `/tmp`; macOS `dirhelper` at
   3 days), so a lease is held only while its path still names the locked
   file: the recorder checks this after locking, and a running watcher
   refreshes its files' times hourly and fails closed if the file was removed
   or replaced.

   > **Operator decision, 2026-11-13: the mechanism is confirmed.** It was
   > this design's reading of the decision of 2026-11-12 until then. Each
   > recording is pinned to its own agent process through the agent's session
   > registry (its session map). A contended lease joins, as a companion, for
   > an agent whose session store maps sessions to processes (Claude Code
   > today), and otherwise the recording reports the classes its transcript
   > would give as unknown, never as zero. The lease files and the ledger of
   > recorded native sessions that `ah session import --upload` skips stay
   > outside the AHR. The decision names Claude Code only as today's
   > example: Codex keeps its session map on Linux (its open rollout,
   > above), as written (operator, 2026-11-13).

4. A pre-spawn baseline limits replay and descriptor use, but is only an
   additional boundary and never ownership proof by itself. Without an expected
   native session ID supplied by the launcher, every ordinary session file in
   that baseline is ineligible even if it is replaced or appended after launch.
   A shared SQLite store is the sole path-level exception: the same database
   object may become eligible only for a newly created, non-baseline session row
   under the rules below. Files first observed after launch are subject to the
   same cwd, timestamp, session-ID, and lease checks. The one exception is
   a transcript the launcher names as the session the child resumes
   (`ah agent record --follow-native-session <path>`): one it installed
   itself (`ah session resume --agent`, `ah session resume-ahr`), or an
   existing native session it resumes in place after finding that no live
   process owns it (`ah session resume --native`; Fleet-Session-Archive.md
   §5), which the launcher marks with `--follow-native-session-in-place`
   so that the recorder leaves it out of its ledger of recorded native
   sessions (Fleet-Session-Archive.md §3 "Exclusions"). A direct launch
   whose agent arguments resume a Claude Code session in place by its id
   (`ah claude -- --resume <id>`, without `--fork-session`) names the id
   instead (`ah agent record --resume-native-session <id>`). So does a runner
   that adopts a session in a live upgrade, whose hand-off's argv resumes the
   session in place (Live-Upgrades.md § Stop and resume, step 4). That runner
   continues the same Agent Harbor session, so its recording opens the
   session's next segment; the other launches above start a new session, whose
   recording starts at its segment 1
   ([Auto-Daemonization.md § AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream),
   item 3). The recorder takes the named session's one main transcript
   (`<id>.jsonl`) from the baseline of the launch's own native roots and
   follows it, as an in-place resume, under the rules below, provided it
   declares that id and no live process owns it (a Claude Code session registry
   entry or an open descriptor). When it may not (no such transcript, several, a
   rule below fails, a live owner), the launch is not refused, since the agent's
   own resume is not the recorder's to stop: it records as a launch that
   resumes nothing, with the transcript ignored, and logs why. It is followed from its length when the
   launch was prepared, so only what the child appends is forwarded and the
   history it was installed with is not. Naming it reaches that one file and
   no other: it must be a regular file with one link (never a symlink or a hard
   link) that the baseline
   scan of the launch's own native roots found, a main transcript (not a
   sub-agent's) of Claude Code or Codex whose watcher can start at a byte
   offset, declaring a session ID and the launch's canonical workspace, and
   empty or ending at a record boundary (`\n`), so the offset is the first
   byte of the next record; otherwise the launch with native ingestion is
   refused. It pins the session for the watcher's lifetime, as a discovered
   one does, so a sub-agent transcript it spawns joins it by lineage and a
   second root session fails closed. Each forwarded event is revalidated:
   the same filesystem object with one link, never shorter than the start
   offset, the
   same declared session and workspace (the launch time boundary does not
   apply: the session predates the launch by construction), and an event
   whose offset is before the start fails the source closed. A second
   exception (approved: operator, 2026-11-11) is a session the recorded
   launch's own arguments continue: `codex resume` / `codex exec resume`
   with a session ID (a UUID) or `--last`, and `opencode --session <id>` /
   `-s <id>` / `--continue` / `-c` (`ah_agents::launch_resume`). The
   recorder names it before the child starts, from the launch's own
   arguments, so the expected native session ID is still supplied before
   spawn: the ID the arguments give, else the launch workspace's most
   recently updated session in the baseline among those the agent itself
   picks from, as the agent picks it: only interactive sessions (`cli`,
   `vscode`) for `codex resume --last` without `--include-non-interactive`
   (with it also `exec` and `mcp`; every source for
   `codex exec resume --last`), only top-level sessions for
   `opencode --continue`. None is
   named when two candidates tie, when the agent's pick is not a top-level
   session (a Codex sub-agent's or forked thread), or when the arguments do
   not tie the session to the workspace or to one ID (`--all`, a session
   name, the resume picker, `--fork`, `--continue` with `--session`). The
   named session is followed only when it is the one top-level baseline
   session of the launch's workspace with that ID that the agent wrote to
   after the launch started (a rollout grown past its baseline length, as
   the same object; an OpenCode session file rewritten or given a message,
   or a shared-store row updated or given a message since the launch), from
   its state at launch: a rollout from its baseline length with its
   `session_meta` header sent first (Codex appends to it without a new
   one), an OpenCode session with only the messages created since the
   launch started (its history boundary). Each forwarded event is
   revalidated as for the named transcript (same object, same declared
   session and workspace). A launch that names a transcript with
   `--follow-native-session` follows that one instead. The named session
   is followed only as rule 3 allows for a new one: when the session map
   names this recording's child for it, or, unmapped, by a first recording
   still alone on its tuple, so a companion never continues the session
   another recording's agent is running. A second launch-valid root session
   of this recording's own still fails closed.
   What this admits that the rule otherwise excludes is an unrecorded
   process (the user running the agent directly with the same home and
   workspace) continuing that one session during the recording: its turns
   are ingested into this recording. Every other baseline file stays
   ineligible.

   A third exception is a Claude Code fork that names its own id
   (operator decision, 2026-11-18, relayed by agent-upgrades; inbox7's
   question in `~/ah/inbox7-questions.md`). A launch whose agent arguments
   fork a session with `--fork-session` and name the fork's id with
   `--session-id F` (the Manager's proxy-fed baseline forks,
   `--resume S --fork-session --session-id F`, Manager-Agent.md § "the
   proxy-fed baseline host") names F to the recorder:
   `ah agent record --fork-native-session F`, with
   `--fork-native-origin S`, or else the recorded command's own
   `ah claude … --` arguments (`ah_agents::launch_fork`). The fork writes a
   new transcript, `F.jsonl`, that opens with S's copied history. Those
   records keep their own times, all before the launch, so the first-record
   time bound rejects the file. Discovery accepts it instead when it is a
   new main transcript named `F.jsonl` (not in the pre-spawn baseline, not
   a sub-agent's), a regular file with one link, whose first complete
   record declares F (or S, whose records open it) and the launch's
   canonical workspace, and that was born at or after the launch. Its file
   system birth time (`statx` `STATX_BTIME` on Linux, `st_birthtime` on
   macOS, the creation time on Windows) bounds it in place of the first
   record's time, with the same 2 s lower tolerance. A file system that
   reports no birth time cannot bound it, so the transcript is not
   accepted, and a debug line says why. Rule 3 attribution and the lease
   apply exactly as for any other candidate. The copied history is
   skipped: a record is forwarded only when its own time is at or after the
   launch, to the millisecond and with no tolerance, since a copied fed
   reply written just before the fork must never pass as the fork's. A
   record that carries no time is forwarded only after such a record. The
   record's own time decides, not a byte offset, because the end of the
   copy is not known when the file is found and Claude Code's watcher
   releases a turn's records in causal order. Each forwarded event is
   revalidated: the same filesystem object with one link and the same
   birth time, still named `F.jsonl`, still declaring F or S and the
   launch's workspace. The transcript is left out of the ledger of recorded
   native sessions, as an in-place resume's is, because it holds history
   this recording never saw.

   Discovery evaluates a
   poll's candidates as a set, leaving out every session rule 3 makes
   another's, or unmapped where this recording may not follow one: more
   than one launch-valid session ID is
   ambiguous and emits nothing. One discovered session ID is pinned for the
   lifetime of the watcher; if another launch-valid ID appears later, all
   forwarding stops. One exception: the session a Claude Code agent goes on
   in after `/clear`, which it writes to a new top-level transcript linked
   to nothing (#682). The watcher reads the live-session registry entry
   (`<config dir>/sessions/<pid>.json`, in the store of the pinned main
   transcript) that names the pinned session, when exactly one entry of a
   live process does and that process is the recorded agent (the PTY child)
   or one it started. When that same entry, its process still live and
   still the same process (the same pid, and the same start time where the
   entry records one), names a new launch-valid session, the watcher follows
   that one as the pinned session from then on. While such an entry is
   known, a new session it does not name is never forwarded and stops all
   forwarding once it has gone unnamed for 5 s; without one (another agent,
   an older Claude Code, an agent in its own PID namespace, whose entry this
   host cannot check), and once the agent has exited, it stops all
   forwarding at once, as before. The leases remain held until all per-file
   forwarders stop.

5. Discovery canonicalizes roots, pins each root's filesystem identity while
   acquiring its lease, and rejects session-file symlinks. A replaced root
   terminates discovery. The recorder never creates a root: one that does not
   exist yet is watched at its prospective canonical path (its deepest
   existing ancestor, canonicalized, joined with the plain names below it),
   has no pre-spawn baseline, and is pinned when discovery first finds it, as
   a real directory still reached at that path; from then on it is held to
   that identity like any other root. A forwarder revalidates the pinned file identity and
   ownership metadata before emitting each event, and stops if the path is
   replaced or its proof changes. A shared store present in the pre-spawn
   baseline must also retain that exact filesystem identity; replacing the
   database cannot make a new set of rows launch-owned.

Native-home traversal, metadata reads, and shared-store row enumeration MUST
have explicit resource bounds. Exceeding a bound or encountering an incomplete
directory scan fails closed instead of silently omitting a candidate. Event
handoffs from watcher to recorder and recorder to REST use bounded queues with
backpressure; semantic events are not dropped merely because a consumer is
temporarily slower than its producer.

#### Discovery wakeups

**Requirement (operator, 2026-11-18): an idle recorder MUST NOT
rescan native session directories on a timer.** The reason: a recorder whose
agent waits for input spent about half of its CPU rescanning Claude Code's
`projects` tree and re-reading the live-session registry several times a
second (0.6.17, measured on a workstation), and the cost grew with recorders
times session files until fleet hosts burned whole cores on it. Discovery
semantics are unchanged by this: no native session event is lost or
forwarded twice, and events keep their order.

**Requirement (operator, 2026-11-25): a recorder MUST NOT watch
other sessions' transcripts.** The reason: with the first design below,
every recorder watched Claude Code's whole `projects` tree, so every append
of every session of the home reached every recorder. With 116 recorders on a
macOS host (pin 25), `fseventsd` ran at 137-196 % CPU and the load average at
97-147, against 17-36 on the previous pin: a hundred sessions appending, each
append delivered at once to a hundred FSEvents streams. A recorder watches
only what can hold its own launch's sessions, plus the entries of the
directories above them, and the platform's notification service never
carries other sessions' writes to it.

**Requirement and direction (operator decision, 2026-11-25,
relayed by agent-upgrades): native-session discovery watching moves into the
one per-user daemon.** The operator's words: "The correct solution here seems
to be to move the monitoring to the single instance of the daemon." The
daemon holds one watcher over the agents' native roots
(`~/.claude/projects` and the others), coalesced over about a second, and a
recorder subscribes to it for the changes of its own session only (or is
told over its existing channel that its session's files changed), so the
platform's notification service carries each change once per host, not once
per recorder; a recorder whose daemon cannot be reached keeps the narrow
watch below (or its low-rate rescan) as the fallback. A recorder's watching
cost MUST be proportional to its own session's changes, not to every
session's. **Status:** implemented ([§ Discovery wakeups through the
daemon](#discovery-wakeups-through-the-daemon)): a recording whose daemon
serves it subscribes to the daemon's hub. The design below is the stopgap
that meets the requirement above it on its own, and is what a recording does
whenever the daemon cannot watch for it.

Design (serves the requirements above):

- **A pass runs on a change.** Each watched directory is watched in one of
  three modes: _recursive_ (the directory and everything below it, every
  change), _contents_ (its own entries and their data) or _entries_ (its own
  entries being created, removed or renamed, never a file's data). Discovery
  watches:
  - Claude Code's root, `<config dir>/projects`, for its entries only, and
    the launch's own project directory under it recursively: Claude Code
    writes a session's transcript, its sub-agents' transcripts
    (`<session>/subagents/`) and its tool output in
    `projects/<slug of its working directory>`
    (`ah_core::agent_paths::claude_project_dir_name`), so the project
    directories of the launch's working directory, as given and with
    symlinks resolved, are the only ones that can hold its sessions. The
    project directory is watched from the pass after its creation is
    reported. On a file system that ignores case (macOS, Windows) the
    directory is matched without regard to case. A project directory of
    another name in which a pass finds a source this recording follows (a
    working directory Claude Code spelled otherwise) is watched in the same
    way from then on. A session written in any other project directory is
    still found, by the safety rescan below;
  - every other native root recursively;
  - the directory each root is in (or, for a root not created yet, its
    deepest existing ancestor) for its entries;
  - the directories beside the roots whose files it reads, for their
    contents: Claude Code's live-session registry (`<config dir>/sessions`),
    and AntiGravity's state directory and its `cache` (the `history.jsonl`,
    `agy*.log` and `conversation_metadata.json` its proof correlates a
    transcript with).

  A path asked for in two modes is watched in the wider one. The
  notification each platform uses:
  - **Linux**: inotify. Each mode has its mask; an entries watch has no
    `IN_MODIFY` or `IN_ATTRIB`, so writes to files directly in the watched
    directory (Claude Code's `history.jsonl` in the config directory) are
    not delivered.
  - **macOS**: an FSEvents stream for the recursive and contents watches, and
    kqueue `EVFILT_VNODE` (`NOTE_WRITE`, `NOTE_DELETE`, `NOTE_RENAME`,
    `NOTE_REVOKE`) on a descriptor of each entries-watched directory. An
    FSEvents stream always covers everything below its paths, so a stream
    over `projects` would deliver every session's writes; kqueue reports a
    directory's own entries only and does not involve `fseventsd`. kqueue
    does not name the entry, so the directory is listed and compared with
    its last listing (names and inode numbers). The stream gathers changes
    for 1 s before it delivers them, without `kFSEventStreamCreateFlagNoDefer`:
    a burst of writes is one delivery, and discovery sees a change at most a
    second late. It asks for file-level events
    (`kFSEventStreamCreateFlagFileEvents`), because the decision below is
    taken per file (a followed transcript's appends wake nothing). A stream
    replaced because its paths changed resumes from the last event the
    previous one delivered. The `notify` crate's FSEvents watcher was used
    before: it has no latency, always sets `NoDefer`, and filters a
    non-recursive watch only after `fseventsd` has delivered the whole
    subtree's events.
  - **Windows**: `ReadDirectoryChangesW`, whose non-recursive watch reports
    the directory's own entries.

  A pass is the same full pass as before; only what starts it changes. Watches are brought up to date at
  the start of every pass, before the pass reads anything, until they hold
  still, so a change after a watch is added is reported and one before it
  is seen by the pass. A path a recursive watch covers is not watched again.
  Watches never follow a symlink. Reads are not changes, and on Linux they
  are not subscribed to at all (no `IN_OPEN`, `IN_ACCESS` or
  `IN_CLOSE_NOWRITE`): discovery reads the files it checks itself, and every
  other reader of a shared home (another recorder's scan, an agent reading
  its transcript) would wake every recorder. Measured with a watcher that
  subscribed to `IN_OPEN`, eight idle recorders on a host whose other
  recorders still rescanned on a timer used 4.5 cores. A directory created
  under a root is watched before its creation is reported, so the pass it
  starts sees every file created in it before the watch, and the watch
  reports every file after.

- **Which changes matter.** A change of a root or a directory above it, and
  any change of a native session file whose verdict can depend on its data,
  starts a pass. These do not:
  - a data change (a write or append; on Windows every
    `FILE_ACTION_MODIFIED`) of a file whose verdict cannot depend on its
    data: a pre-spawn baseline file (except a shared store, and the earlier
    session a launch continues, which is found by being written to), a
    source already followed (its own forwarder revalidates it before each
    event), and a file whose complete first ownership record the launch
    filter rejects (an append-only Claude Code or Codex transcript of
    another workspace or time: appending cannot change that record). A
    rejection is settled only on that record; one for any other reason (the
    file could not be opened, was replaced while read, has no complete record
    yet) is not. A settled rejection is held to the file's identity and
    creation time, so a new file at the path is looked at again;
  - any change of a file under a root that is no native session file (another
    session's tool output), except a shared store's SQLite write-ahead log,
    journal or shared memory file. A change of a directory under a root does
    start a pass;
  - a change in the session map, except an entry of the agent's own process
    tree (`<pid>.json`, the pid descending from the recorded agent) while the
    pinned session's registration is looked for or a candidate waits to be
    named: only such an entry can name this recording's process, and any
    other can at most make a candidate another's, which it already does not
    follow. The map is still read on every pass, as rule 3 requires. A
    change reported for an entry makes its next read parse it again;
  - a change of an AntiGravity proof input while no transcript is proven for
    now only.
- **Timers that remain** are deadlines of the discovery's own state, each
  bounded: a candidate this recording would follow whose identity proof
  needs a consecutive pass (a waiting sub-agent whose parent has just been
  followed is one), and a new top-level transcript waiting for its
  registration (at most 5 s), are passed at 150 ms; a deferred registry
  lookup at its 1 s interval, and, when the registry cannot be watched (a
  symlink, no watcher), its lookups for the first 60 s after the pin;
  candidates whose verdict can change with nothing under a root changing (a
  session the map does not name yet, an ambiguous set) after 1 s, 2 s, 4 s
  and so on up to the safety rescan, again from 1 s after any change that
  starts a pass; and one more full walk 1 s after the watch began to cover
  something new (`DISCOVERY_CONFIRM_WALK_DELAY`), for what was written while
  the new coverage took effect where that is not synchronous (the daemon's
  hub learns a widened subscription from a frame). Until 2026-11-26 passes
  also ran at 150 ms for 5 s after a change of a file proved for now only,
  of a directory, or after lost changes. They are gone: the file's further
  writes and the directory's new files are changes the watch reports, a
  directory's own watch is added before the pass reads it, and lost changes
  start a full walk. Another's session keeps none of these
  going; an unmapped one this recording may not take keeps only the decaying
  recheck, since its verdict can change with nothing under a root changing
  (the grace of a lease that names no agent, another recording ending). A **safety rescan** runs every 2 minutes as the backstop for
  a change the platform did not report, and forgets every settled
  rejection. A discovery learns that its recording stops from the
  recording's stop notice (`NativeSessionWatchPlan::with_stop_notice`,
  notified with the stop flag by `ah agent record` and the passthrough
  recorder), that a forwarder failed the source closed from a notice of its
  own, and that the recorder's receiver is gone from the channel; it wakes
  for none of them on a clock. Only a recording that gives no stop notice
  has its flag looked at every 150 ms while discovery waits. No two passes
  start less than 150 ms apart, so a burst of changes is one pass.
- **A shared store's cursor.** A shared store (OpenCode's `opencode.db`,
  Goose's `sessions.db`) gains its sessions as rows, so a write to it or to
  its write-ahead log can matter, and every session's every message is such
  a write. Once the recording's session is pinned and no candidate waits to
  be proven (none unsettled, proven for now only or awaiting its consecutive
  pass), all a pass reads of a store is its identity and its session rows:
  each session, its workspace, its parent and its creation time. A change
  that wakes discovery and names only shared stores and their `-wal`,
  `-shm` and `-journal` files then reads each store's cursor first, a digest
  of exactly that (`SharedStoreCursors`, `shared_store_cursor`), and starts
  a pass only when the cursor moved since the last look: a new row (a
  sub-agent's session, a second launch-valid session, which fails closed), a
  removed or edited one, a replaced store. Another session's messages, and
  the `time_updated` each message moves, are no pass. The cursor is read at
  most once per 150 ms, before the pass it may start, so that pass reads at
  least what the cursor saw; a store whose cursor cannot be read is passed
  as before. Before the pin a store's every write still starts a pass: the
  session a launch continues is found by being written to.
- **The index of native files.** A pass does not walk the roots to learn
  which session files they hold. Discovery keeps the files its last full
  walk found and amends them with every change its watch reports: a changed
  path that is now a session file is added, one that is gone (or is no
  longer a regular file) is dropped with everything under it, and a changed
  directory is walked by itself. A pass woken by its own session's write
  therefore reads that path, not every project directory of the home. The
  roots are walked whole on the first pass, after lost changes, whenever
  the watch begins to cover something it did not (a watch added or walked
  again, a wider interest, the daemon taking over or giving back the watch:
  a change made there before was not reported), on every pass of a
  discovery while it runs on its timer, and with the safety rescan. A file
  under a root that the watch does not cover (another workspace's project
  directory in Claude Code's narrowed `projects`) is found by the safety
  rescan, as its changes never woke a pass either.
- **Lost changes.** A queue overflow the platform reports (inotify
  `IN_Q_OVERFLOW`, FSEvents `MustScanSubDirs`), or more distinct changed
  paths than the recorder keeps (4096), starts a full pass, and on Linux the
  recursive watches are walked again so a directory whose creation was lost
  is watched. A watched directory beside the roots that is removed and
  recreated is watched again on the next pass.
- **Fallback.** When the roots cannot be watched (no watcher can be made,
  the per-user inotify watch or instance limit or the process's open-file
  limit is exhausted, or the watcher reports a failure later), discovery runs
  on a timer until they can be again: a recorder that cannot watch keeps its
  transcript. The timer is temporary, since the requirement above holds for a
  recorder whose watch failed once as for any other:
  - _It tries to watch again_ 1 s after the failure, then 2 s, 4 s and so on
    after each attempt, up to the safety rescan's interval (2 minutes). An
    attempt asks the daemon first
    ([§ Discovery wakeups through the daemon](#discovery-wakeups-through-the-daemon))
    and then makes a watcher of its own. A watch that then fails again
    continues the growing interval, unless it had held for longer than the
    longest interval: a watcher that keeps failing is not made once a second.
    Each attempt comes up to a fifth of its wait later, at random, so that
    recorders whose watches failed together do not try again together.
  - _A met watch limit is tried again after minutes_ (inotify's `ENOSPC`, whose
    limit all processes of the user share): after 1 minute, then twice as long
    each time, up to 15 minutes, by a recorder and by the daemon's hub alike.
    Each attempt takes the watches that are left for a moment, from whoever asks
    for one then. What is watched already stays watched. The limit is logged
    once until it has passed, with the setting's name
    (`fs.inotify.max_user_watches`), its value and the number of watches this
    watcher holds.
  - _On its return_ discovery walks its roots whole once, and once more 1 s
    later, as whenever its watch begins to cover something new, and nudges
    every followed file's watcher. A source it follows stays followed, so
    what was written meanwhile is forwarded once. Passes then run on changes
    only.
  - _The pause between timer passes grows_ while nothing changes: 150 ms after
    a pass that saw a new or changed candidate of this recording's, then twice
    as long after each pass that saw none, up to 5 s
    (`DISCOVERY_TIMER_MAX_PAUSE`). Other sessions' writes do not shorten it,
    and neither does a followed transcript that grew: that needs its reader,
    not a walk of the roots ([§ Tail wakeups](#tail-wakeups)). The deadlines above still hold, and
    the recording's stop ends the pause at once.
  - _A new session is still found at once_ where the roots are narrowed (Claude
    Code): the project directories this launch's sessions are created in are
    looked at every 150 ms between two passes, one `stat` each, and a change
    starts a pass.
  - _A short run's session map is still seen_ (rule 3): between two passes the
    registry directory's modification time is looked at every 150 ms, and its
    entries are read for 1 s after it moved. Where only a pass can read the
    map (an open descriptor), a recording that follows no session yet, and may
    not follow one the map does not name, keeps the 150 ms pause for its first
    minute on the timer (`SHORT_RUN_PROMPT`); then the pause grows to 1 s
    (`SHORT_RUN_MAX_PAUSE`), since each pass walks the whole store and the
    agent may stay idle for hours. A run shorter than that may then go unseen.
  - _Each fallback and each return is recorded_ with its reason
    ([§ Discovery watch reports](#discovery-watch-reports)).
- **Waiting sub-agents.** A sub-agent's transcript that satisfies the launch
  boundary, but whose parent session this recording does not follow, waits
  for that parent: every sub-agent another session of the home starts is one
  (rule 3 joins a sub-agent by lineage, whatever its workspace). A waiting
  transcript is neither held open nor read again. Each pass looks only at the
  file's identity and creation time, and the safety rescan also at its size
  and modification time; a file that differs is proven again. A change of its
  data starts no pass, as for a settled rejection: its lineage is in its
  first records. It is not rejected: once its parent is followed it is proven
  from the start, on consecutive passes, and followed. A home where only
  other sessions' sub-agents are candidates is not ambiguous.
- **Resources.** Each recording holds one inotify instance on Linux, and on
  macOS one kqueue descriptor, one descriptor per entries-watched directory
  and one FSEvents stream with its run-loop thread. Only one recording runs
  in a recorder process, so that is also one of each per process. On Linux
  it holds one watch per directory it watches: for Claude Code, the
  directories of the launch's project directory and a few above it, no
  longer every directory of `projects`. The per-user limits are
  `fs.inotify.max_user_instances` and `fs.inotify.max_user_watches`
  (<https://man7.org/linux/man-pages/man7/inotify.7.html>); a fleet host
  running many recorders sizes them for that, and a recorder that hits them
  takes the fallback above.
- **Session map reads.** A registry entry file is parsed once per version
  (its filesystem object, size, modification and change times, or a change
  reported for it); whether its process is still live is checked on every
  read, since that is not content.
- **Measured.** Each discovery counts its passes, the directories it lists,
  the registry entries it parses and the file-system events its watches
  receive (`DiscoveryStats`); the
  `idle_discovery_does_not_rescan_its_roots_on_a_timer` test holds idle
  recorders over a populated home to a budget of them and of CPU, and
  `other_sessions_writes_do_not_reach_idle_discovery` holds a recorder to
  receiving no event at all from other sessions' writes. Measured on an idle
  macOS host (`native_discovery_idle_measure`'s `measure_busy_claude_home`:
  100 recorders sharing one home, each following its own session appended to
  every 250 ms, 30 s): `fseventsd` 86.6 % CPU and 70,795 deliveries/s to the
  recorders with the whole-tree watch, 4.6 % and 100/s (one coalesced
  delivery per recorder per second) with this design.

#### Discovery wakeups through the daemon

Design (serves the operator decision of 2026-11-25 above, and
[Auto-Daemonization.md AD-REQ9](Auto-Daemonization.md)):

- **One watcher per host.** The per-user daemon holds a native-watch hub: one
  file-system watcher (the backends of [§ Discovery
  wakeups](#discovery-wakeups): inotify, kqueue and FSEvents, or
  `ReadDirectoryChangesW`) over every root and side directory its subscribers
  ask for, each once, released 5 minutes after the last of them left. On Linux it
  watches the project directories its subscribers name, and a root whole only
  for a subscriber that asks for all of it: inotify takes one watch per
  directory of a number limited per user, and `projects` can hold more
  directories than are left. Elsewhere a root is
  watched whole even when every subscriber narrows it: the hub is the host's
  only watcher, so each change is delivered once whatever it watches, while a
  watch narrowed to the union of the subscribers' project directories changes
  with every new project directory (an FSEvents stream whose paths change is
  replaced, and replays its history). Measured with 100 subscribers, that
  replacement cost `fseventsd` more than the changes did. The subscribers'
  narrowing is applied when changes are routed.
- **A subscription is a connection.** A recorder opens its own connection to
  the daemon's `task_manager_sock` and sends `RegisterNativeWatchSubscriber`
  as the first frame, as a prompt subscriber does with
  `RegisterPromptSubscriber`. It names the recording's session, its roots
  (each whole, or narrowed to the entries that can hold the launch's sessions,
  as [§ Discovery wakeups](#discovery-wakeups) narrows Claude Code's
  `projects`) and its side directories. The daemon answers
  `NativeWatchAccepted`, or `NativeWatchUnavailable` with a reason when it
  cannot watch them. Closing the connection ends the subscription. The
  recorder's control connection carries none of this, so a recorder or daemon
  of another version never sees a frame it cannot decode on the connection
  that controls the session.
- **Where the daemon is reached.** A recorder tries the addresses its control
  link tries, in the same order: the socket it was handed, the transition path
  of a daemon that predates `run/`, and, in the runner of a supervised launch,
  the daemon's stable socket (`--daemon-socket`). The socket such a runner is
  handed belongs to its daemon's process and is gone with it; the successor
  serves the stable one. It connects as the control link does.
- **Nudges carry only the subscriber's changes.** The daemon sends a
  subscriber `NativeSessionFilesChanged`: the changed paths its subscription
  covers, each with its kind (data or structure), or `rescan` after lost
  events. Each change is matched against every subscription's interest by
  path once, in the daemon. A subscriber receives nothing for another
  session's writes, so its cost is proportional to its own session's changes.
  Nudges are coalesced: at most one per subscriber per
  `NATIVE_WATCH_NUDGE_INTERVAL` (1 s), after the platform's own coalescing.
  A subscriber that falls behind gets one `rescan` in place of its backlog.
- **The recorder judges, the daemon routes.** What a change means
  (`discovery_interest`, settled rejections, followed sources) stays in the
  recorder's discovery loop, which treats a nudge exactly as a change its own
  watcher reported. The daemon keeps no per-session discovery state beyond the
  subscription.
- **Fallback.** A recorder whose daemon is not running, cannot be reached,
  predates this protocol (it fails to decode the first frame and drops the
  connection), or answers `NativeWatchUnavailable`, watches for itself as
  [§ Discovery wakeups](#discovery-wakeups) describes. A connection lost
  later (the daemon was replaced) returns the recorder to its own watch until
  it subscribes again. A recorder never runs both at once. One that can do
  neither runs on its timer and keeps trying both, as "Fallback" there
  describes. A failure its own watcher reported before the daemon took over
  is forgotten when the daemon does. A path the hub cannot watch
  ends only the subscriptions that need it, at once or later: the others keep
  their watch, in the same watcher. After it
  met the host's watch limit it refuses what needs new watches, without trying,
  until the next attempt is due ([§ Discovery wakeups](#discovery-wakeups),
  "Fallback"). It goes on
  watching for a subscriber that is gone for 5 minutes, longer than a recorder
  waits before it asks again, unless the limit is met: a walk slower than the
  recorder waits for its answer serves its next attempt. A refusal is
  logged as a warning with its reason, the watch limit once until it has passed.
- **Measured.** The hub counts its OS watches and its deliveries per
  subscriber. Its tests hold N subscribers to one watcher, and a subscriber
  to zero deliveries from other sessions' writes.

#### Discovery watch reports

Design (serves the requirement of 2026-11-18 above): an operator must be able
to tell from a deployed recorder why it does not watch. Its log file cannot
be relied on for that: a recorder started by a recorded agent inherits the
quiet `RUST_LOG=error` a recorded child is given, which drops warnings.

- Each time discovery falls back to its timer, and each time it returns to
  watching, the recording writes a `SessionActivityObservation` named
  `session.native.discovery-watch` to its AHR (to the recording only, as
  `session.native.attribution` is), and the recorder logs the same as a
  warning and an info line. The payload is:

  ```json
  {
    "watching": false,
    "by": "timer",
    "reason": "cannot create a file-system watcher: Too many open files (os error 24)",
    "failed_attempts": 0,
    "timer_ms": null
  }
  ```

  `by` is `timer`, `own-watch` or `daemon`: what discovery runs on from now
  on. `reason` is why the watch failed; on a return, the reason of the
  fallback that ends (the last one an attempt met). `failed_attempts` and
  `timer_ms`, on a return, are how many attempts failed and how long
  discovery ran on its timer.

- An attempt that fails writes nothing unless its reason differs from the
  last one reported, so a recorder that can never watch writes one event per
  reason.

#### Tail wakeups

Requirement (operator, 2026-11-26, the redundancy audit's residue): a
recording whose agent waits for input costs nothing on a clock. A followed
file's watcher had polled it every 50 ms (`DEFAULT_POLL_INTERVAL`, several
blocking-pool file operations per tick), and each forwarder had looked at its
flags 20 times a second. Together they were most of an idle wrapper's timer
wakeups.

Design:

- **The discovery watch nudges the followed files' watchers.** Discovery
  already watches every followed file's directory, with its own watch or the
  daemon's ([§ Discovery wakeups](#discovery-wakeups), [§ Discovery wakeups
  through the daemon](#discovery-wakeups-through-the-daemon)), and every change
  it takes names its path. The recorder starts each followed file's watcher
  with a nudged wake (`TailWake`, `SessionFileWatcher::set_tail_wake`) and
  passes every change to that path (under the spelling discovery found, or the
  file system's canonical one) to the watcher. After lost events (`rescan`) it
  passes the change to every watcher. At the end of its file, a watcher waits
  for a nudge. A nudge given while the watcher reads is kept, so no change is
  missed between the end of a read and the next wait.
- **Fallback.** A nudged watcher also looks again after
  `TAIL_NUDGE_FALLBACK` (2 s) without a nudge. That bounds the delay on a
  change the watch did not report. While discovery runs on its timer (the
  roots cannot be watched), it looks at each followed file every 150 ms
  between two passes, one `stat` each (a shared store and its write-ahead log),
  and nudges the watcher of one that changed; each pass nudges every watcher. A
  watcher started then is nudged like any other, so it does not go on polling
  after discovery has returned to watching. A watcher nothing
  nudges (any consumer other than the recorder, a one-shot read) keeps the
  50 ms poll.
- **Holds still keep their clock.** While Claude Code's causal gate holds a
  record for a parent, the watcher's wait is bounded by the poll interval so
  that `CAUSAL_HOLD_LIMIT` still releases it.
- **Forwarders wait for an event or a word from discovery.** Discovery raises
  a forwarder attention signal once the recording stops or fails closed, and
  whenever discovery ends. A forwarder ticks (`FORWARDER_TICK`, 50 ms) only for
  what no event announces: until its main transcript is first read to its end,
  and while it drains a stopped recording. During a drain each tick nudges its
  watcher, which then reads the agent's last writes as quickly as polling did.
- **Latency.** A line the agent appends is read when its nudge arrives:
  immediately after the platform's own coalescing with the recorder's own
  watch, and at most `NATIVE_WATCH_NUDGE_INTERVAL` (1 s) after the previous
  nudge through the daemon. The first nudge after a quiet second is sent at
  once.
- **Scope.** The watchers of one append-only file take the wake: Claude Code,
  Codex, Gemini, Qwen, Grok and Copilot. So do the watchers of the shared
  SQLite stores a recording follows, OpenCode's and Goose's: a store is written
  through its write-ahead log, so a change of `<store>-wal` (or `-shm`) is
  routed to the watcher of `<store>`, which then runs its session's queries
  once instead of every 50 ms. The other watchers still poll; none of them
  follows a recording (Cursor's store watcher serves `ah session file`).
- **Measured.** `DiscoveryStats::tail_wakeups` counts the waits nudged
  watchers ended and `forwarder_wakeups` the forwarders' ticks. The tests hold
  an idle followed session to at most two of each and fewer than 20 read
  syscalls in 3 s, against 60 of each when polling. They also require a line
  appended afterwards to be forwarded within 1.5 s while the fallback is
  60 s, with the recording's own watch and through the daemon.

The default local discovery root is the AH-managed agent home. A recorder may
also inspect an explicit native home or child `HOME`/`XDG_DATA_HOME` supplied to
the launch, but MUST NOT fall back to the recorder process's ambient Codex,
Claude, Goose, OpenCode, or Grok home. A shared multi-session store is eligible
only if discovery finds exactly one row whose stable session ID, canonical
workspace, and creation time satisfy the launch boundary, and its watcher pins
that ID for its entire lifetime. The pre-spawn baseline records the IDs already
present in a shared store; those rows remain ineligible after mutation, and a
store that could not be parsed at baseline remains ineligible for the launch.
Stable OpenCode and Goose SQLite enrichment uses this rule: an ambiguous or
malformed database fails closed without disabling the core PTY/AHR recording
path or AH orchestration events. Guest replay applies the same row selection and
pinning, so a newer foreign session cannot take over an already selected
database. A local recorder projects the same ownership-proven native event into
its full-fidelity AHR fusion payload and the bounded REST/WebUI representation.
That representation keeps up to 16 KiB characters of each agent message or
thinking block, and of each tool output
(`NATIVE_SESSION_AGENT_MESSAGE_MAX_CHARS`, `NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS`).
The server reads an agent's reply from it: the Manager's decision is the
last JSON object of its fork's reply
([Manager-Agent.md](Manager-Agent.md) § The evaluation scheduler). The agent
message bound was 200 characters until 2026-11-18, which cut every Manager
decision. Guest replay uses the bounded session-event upload representation before the
host stores it in AHR. In both cases, the REST server MUST NOT run a second
native-file discovery pass.

AntiGravity splits ownership metadata across two native append-only records.
The transcript's initial `USER_INPUT` supplies the conversation UUID from its
production path, prompt text, and creation time; the correlated
`history.jsonl` row supplies the same prompt, workspace, and a timestamp within
the documented write skew. Discovery accepts exactly one complete correlated
pair inside bounded reads. Missing, malformed, oversized, duplicate, replaced,
wrong-workspace, or time-mismatched correlation data fails closed. File recency
alone is never sufficient, and local recording and guest replay use this same
shared proof routine.

When `AH_REMOTE_COMMAND_EXEC_SOCKET` routes execution to a VM, container, or
remote host, the host native-session watcher MUST NOT be prepared or started.
The guest-side watcher uploads semantic events through the session recording
transport. The host recorder retains AH orchestration and monitoring metadata,
but it MUST NOT inspect host Codex, Claude, Goose, OpenCode, or Grok state for
that remote session.

At local process exit, the recorder requests watcher shutdown and waits for the
watcher's bounded post-exit catch-up to close the event feed before flushing
fusion and finalizing the AHR. A short idle receive interval is not a completion
barrier because polling and shared-store watchers may still have valid late
events to publish.

#### Correlation Key

The primary correlation key is the **tool_use_id** — it appears in:

- The LLM proxy's `ExpectedEventData.tool_use_id`
- The command trace shim's completion signal (correlated via the expected
  event that preceded it — the shim knows which tool_use triggered the
  process it's monitoring)
- The session watcher's `SessionFileEvent` (for `ToolUse` and `ToolResult`
  entries, parsed from the agent's native format)

For agents that don't use tool_use_id (or for events without one), the
fusion layer falls back to:

1. **Tool name + argument signature** — match by tool name and a hash of
   the arguments
2. **Timestamp proximity** — events within a configurable window (e.g., 2s)
   that share the same tool type are considered correlated

#### Tool-Use Context Propagation Contract

The command-trace shim can only correlate a process it observes back to the
`tool_use_id` that spawned it if the id **reaches** the shim. Timestamp/name
fallbacks are unreliable under a PTY, a wrapping shell, nested tool invocations, or
concurrent tools, so the fusion layer relies on an explicit context-propagation
contract:

- **Hook-driven agents** pass the id forward on the command line:
  `ah agent fs snapshot --tool-use-id <id>` (and equivalent hook calls), so the
  authoritative trigger already carries the id.
- **Wrapper-invoked tools** inherit `AH_TOOL_USE_ID=<id>` in their environment. The
  agent's tool-execution wrapper sets it before spawning the tool process; the shim
  reads it from the process environment (and from the process-tree root, so a
  wrapping shell or a nested child inherits the same id). Concurrent tools each carry
  their own `AH_TOOL_USE_ID`, so parallel executions do not collide on a shared
  ambient value.
- **Precedence:** an explicit `--tool-use-id` argument overrides an inherited
  `AH_TOOL_USE_ID`, which overrides any timestamp/name fallback.

A correlation established **only** by the timestamp/name fallback (no propagated id)
is flagged `correlation: "uncertain"` on the resulting record. An `uncertain`
correlation is usable for display but is **barred from authoritative snapshot
attachment**: the fusion layer MUST NOT bind a `RecSnapshot` to a session event on an
`uncertain` match. Such a snapshot is written **uncorrelated** (as in the timeout
case) rather than attached to a possibly-wrong tool call. Conformance: two concurrent
tools with distinct `AH_TOOL_USE_ID` values correlate to their own snapshots; a tool
with no propagated id and an ambiguous timestamp window produces an `uncertain`
record that is never attached as an authoritative snapshot correlation.

#### Two Orderings

When a tool executes, two things happen asynchronously:

1. The command trace shim detects completion and triggers a snapshot
2. The session file is updated (recording the tool call/result)

These can arrive in either order at the fusion layer:

**Case A: Session event arrives BEFORE shim completion**

```
Timeline:
  t1: LLM proxy → expected event (tool_use_id: "toolu_abc")
  t2: Agent executes tool
  t3: Session watcher → ToolResult for "toolu_abc" at PTY offset B₁
      (agent wrote to session file before shim detected completion)
  t4: Command trace shim → process exited / file closed
      → SNAPSHOT TRIGGERED at PTY offset B₂

Fusion:
  At t3: Buffer the session event
  At t4: Create snapshot S, match with buffered session event via tool_use_id
         Write RecSnapshot with snapshot_id=S, anchor_byte=B₂
         Write RecAgentEvent for the session event
         (snapshot record written alongside session event — both at the
          correct position in the AHR stream)
```

**Case B: Shim completion arrives BEFORE session event**

```
Timeline:
  t1: LLM proxy → expected event (tool_use_id: "toolu_abc")
  t2: Agent executes tool
  t3: Command trace shim → process exited / file closed
      → SNAPSHOT TRIGGERED at PTY offset B₂
  t4: Session watcher → ToolResult for "toolu_abc"
      (agent updated session file after shim detected completion)

Fusion:
  At t3: Create snapshot S, buffer it with PTY offset B₂
  At t4: Match session event with buffered snapshot via tool_use_id
         Write RecSnapshot with snapshot_id=S, anchor_byte=B₂
         Write RecAgentEvent for the session event
         (both written together once correlation is established)
```

In both cases:

- The snapshot captures the workspace **at the trigger**: after the tool's
  own side effects once its execution has quiesced, together with whatever
  else the session wrote meanwhile. It is evidence of one tool's result only
  when nothing else wrote: a snapshot taken while another tool execution of
  the session was running, or while a process the tool left behind still
  held a workspace descriptor, is marked `quiescence: "partial"`
- The `anchor_byte` is from the **shim completion time** (not the session
  event time) because that's when the filesystem was captured
- The records are written to AHR only when both pieces are available

#### Timeout Handling

If one side of the correlation never arrives (e.g., session watcher misses
an event, or the shim doesn't detect a side effect for a read-only tool):

- **Snapshot without session event**: After a timeout (e.g., 5s), write the
  `RecSnapshot` record without a corresponding `RecAgentEvent`. The snapshot
  is still valid — it just can't be correlated with a specific session entry.

- **Session event without snapshot**: Write the `RecAgentEvent` immediately.
  Not all session events produce filesystem changes (e.g., thinking, user
  messages), so many events correctly have no associated snapshot.

#### Non-Filesystem Events

Events that don't modify the filesystem (thinking blocks, user messages,
assistant text) don't need snapshot correlation. The fusion layer writes
these as `RecAgentEvent` records immediately when received from the session
watcher, without waiting for any snapshot — **subject to the monotonic-ordering
rule below.**

**Monotonic ordering: non-filesystem events MUST NOT jump ahead of a pending
buffered event.** Because agents update their JSONL session files
asynchronously, a naive "write non-filesystem events immediately, buffer
`ToolResult`s until the shim completes" policy corrupts the replay timeline: an
agent can finish a long-running tool, write its `ToolResult`, and immediately
write a subsequent `Thought`; the fusion layer buffers the `ToolResult` (waiting
for the shim's snapshot) but flushes the `Thought` at once, so the AHR stream
shows the `Thought` **before** the `ToolResult` — reversing the causal order.
Therefore the fusion layer enforces **strict monotonic ordering per session
stream**: if a `ToolResult` (or any event) is **pending** (buffered awaiting shim
completion / snapshot correlation), **every subsequent session event — including
non-filesystem `Thought`/`UserMessage`/assistant-text events — MUST also be
buffered behind it** and flushed **only after** the blocking operation completes
and the pending event is written. A non-filesystem event is written immediately
**only when no earlier event for that session is still pending**. This preserves
the session's original event order in the AHR stream. Conformance: a
`ToolResult` followed by a `Thought`, where the shim completion arrives **after**
the `Thought` is observed, MUST replay as `ToolResult` then `Thought` (never
reversed); and a `Thought` with no preceding pending event still flushes
immediately.

**"Original event order" means CAUSAL order, not byte order, for a session
format that threads its records.** A format whose records name their
predecessor — Claude Code's and Qwen's `parentUuid` chains — states its own
order explicitly, and that statement outranks the order its batches happened
to reach the file. Claude Code 2.1.272 has been observed writing a turn's
entire post-response batch (`assistant`, its `prompt_snapshot` attachment, the
`turn_duration` record) ahead of its entire pre-response batch
(`file-history-snapshot`, `user`, the attachment chain the assistant threads
onto), with the chain intact throughout. A watcher that forwarded in byte order
would publish the answer before the prompt, and the fusion layer — which stamps
its own detection time rather than reading the thread — would inherit the
inversion.

For such formats the **session watcher** restores the causal order before it
forwards anything: it holds a record whose parent it has not yet seen and
releases it, with its descendants, as soon as the parent arrives. The hold is
**bounded** (`ParentChainGate::CAUSAL_HOLD_LIMIT`, equal to the fusion
correlation timeout), so a record whose parent lives in another file — a
resumed or forked session, a compaction root, or a sub-agent transcript's
first record — is released in byte order rather than held forever, with a
warning naming the missing parent. A watcher that is still holding records is
**not caught up**. Released events are re-stamped so their detection
timestamps never run backwards. Conformance: a transcript whose child batch
physically precedes its parent batch, delivered in a single write, MUST be
forwarded parent-batch-first.

The gate's unit is the **record**, not the event. One record can produce
several events — a Claude Code record holding thinking, text and several
`tool_use` blocks, or several `tool_result` blocks — and the gate holds
them together and releases them together, in the record's own order,
before any record that hangs from it. Released one at a time, a child
record would overtake its parent's later blocks. The events of one record
share its file offset and carry their place in it (`record_part`); a
consumer that de-duplicates events across reads keys them by both.
Conformance: a held record of several events, released by its late
parent, MUST be forwarded whole and in block order, between its parent
and its children.

**Ending a watch: stop, then drain until the channel closes.** The bounded
hold is for a session that is still running. When a consumer ends a watch —
the recorder after the recorded process exits, the in-VM recording's final
replay — it does not wait for the hold to expire. It waits until the watcher
has read its source to the end (`has_read_to_end`, which ignores held
records and is computed from the watcher's latest read, never from an earlier
one), and then stops the watcher. The recorder also stops it when its drain
deadline passes; the final replay instead fails that file's replay, as one
that never reached the end of its source. Stopping releases every record the
causal gate still holds into the event channel, in file order. A record the
agent never completed (a last line without its newline, an OpenCode part still
streaming) is not waited for and not forwarded. The consumer keeps reading
the channel until the watcher closes it, and forwards those records like any
other (`session_watchers::stop_and_drain`). Every watcher closes its channel when
stopped, so the drain always ends. A watcher dropped without being stopped
ends its task too, so no caller leaks a task that polls its source, but
nothing it held is delivered. A consumer that stopped reading at `stop`
would lose the held records whenever its deadline came before the hold's
clock, which is a race a loaded host loses. Conformance: a transcript whose
last record names a parent the file does not hold, written just before the
session ends, MUST reach the recording after its predecessor in the file,
however the hold's clock compares with the drain deadline.

#### Outbound Secret Shielding Events

When Outbound Secret Shielding is active (see
[Outbound-Secret-Shielding](Outbound-Secret-Shielding.md) and
[LLM-Request-Capture](LLM-Request-Capture.md)), the proxy/request-capture layer
emits shielding notifications that the fusion layer writes as immediate
`RecAgentEvent` records (no snapshot correlation). The secret **value is never
recorded**, and the identifier in these events is **never the matched text**:

- `SecretShielded { secret_id, secret_class, count_bucket, direction }` — known/detected
  secret values were tokenized on an outbound request (or rehydrated on a
  response). Used for UI indicators and audit.
- `SecretLeakBlocked { secret_id, secret_class, reason }` — in `strict` mode, an outbound
  body could not be fully scanned and the request was blocked rather than risk
  forwarding a secret unshielded.
- `SecretShieldDegraded { reason }` — `on` mode forwarded a body it could not
  fully scan, or the pattern backstop was disabled; also sets the session's
  `secret_shielding: "degraded"` capability.

**`secret_id` MUST be a static, safe identifier — never the matched value or a
sensitive name (round-3 F6/N6).** A prior draft carried `secret_name` +
`occurrences`, which leaked in two ways: (a) for an **undeclared** secret caught by the
regex/entropy backstop there is no predefined name, so populating `secret_name` with the
**matched string itself** would write the plaintext secret (e.g. an AWS key) into the
immutable AHR record; and (b) even for **declared** secrets, the configured _name_
(`AWS_PROD_ADMIN`, `STRIPE_LIVE_KEY`, `CUSTOMER_DB_PASSWORD`), its file-path source, and
exact occurrence counts are **reconnaissance** about the user's infrastructure. Therefore
in every AHR-visible and site-facing surface:

- **`secret_id`** MUST be a **static signature ID** (e.g. `pattern:aws_access_key_id`), an
  **opaque, deterministic salted hash** of the value, or a config-assigned opaque handle —
  **never** the matched text and **never** the operator-chosen secret name.
- **`secret_class`** is a coarse category (`cloud_credential`, `db_password`,
  `api_token`, `generic_high_entropy`, …), never the specific name.
- **`count_bucket`** replaces raw occurrence counts with coarse buckets
  (`1` | `2-5` | `many`).
- **Exact names, file paths, and source labels appear ONLY in an owner-local audit view**
  (the tamper-evident security audit stream below, or a local operator-only report), and
  are **never** included in site-facing session-event streams or in shared/exported AHR
  files by default.

AHR records persist captured request/response payloads in the shielded form, so replaying a
session shows placeholders there for the secrets that shielding found. What the other parts of a recording
can contain is in [Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md) § "Security and
audit"; a recording is handled as secret material in all cases. Conformance:
an undeclared backstop hit MUST emit `SecretShielded` with a `pattern:*` signature id (or
salted hash), never the matched value; a declared-secret event MUST NOT carry the
operator-chosen name or a raw count in any AHR-visible or site-facing surface; a scan of
exported AHR files for registered sentinel secret values and for secret names finds none
(☐ planned for output that isn't a captured payload).

### Security Audit Stream (tamper-evident) vs. AHR (observability)

AHR is **append-only in file-writing behavior**, but it is **not tamper-evident** and is
**not an authority-grade audit ledger**: it has no cryptographic chaining, no independent
server-side sequence, and no component signatures. A compromised relay, recorder, managed
sandbox, or operator could **silently delete** security-relevant records —
`origin_check_fail`, `SecretLeakBlocked`, a stale-epoch connector call, a `revoke` — and a
later incident review would see an **internally consistent** AHR file with no sign that
anything was removed. AHR is therefore treated as **strong observability, not security
evidence**.

For grant/relay/connector/shielding **security decisions**, a **separate, tamper-evident
security audit stream** is the authoritative record (round-3 N5). It records the same class
of events the third-party integration emits (`connect`, `consent`, `grant_create`,
`relay_attach`, `tool_invoke`, `fallback`, `revoke`, `origin_check_fail`,
`SecretShielded`/`SecretLeakBlocked` decisions) with these properties:

- **Hash- or Merkle-chained records** — each entry commits to the previous entry's hash, so
  deleting or reordering any record breaks the chain and is detectable.
- **Component signatures** — each record is signed by the emitting component (relay,
  recorder, connector, shield) with its own key, so a record cannot be forged or silently
  substituted by a different component.
- **Monotonic per-session/per-grant sequence numbers** — assigned server-side, so a gap
  (a deleted record) is detectable independently of the chain.
- **Periodic signed checkpoints** — the server co-signs the chain head on a fixed cadence,
  bounding how far back an attacker could rewrite even with a component key.
- **WORM / immutability retention** — the stream is written to append-only/WORM storage
  with a defined retention window; it is not editable in place.
- **Cross-linked to AHR ids** — each AHR record that has a security-audit counterpart
  carries the corresponding `security_audit_id`, and vice versa, so an investigator can
  pivot between the observability view and the evidence. **AHR is a _view_ over the audit
  evidence, not the evidence itself.**

Exact secret names, file paths, and source labels (excluded from AHR-visible surfaces per
the shielding-event rule above) MAY appear **only** in this owner-local audit stream. The
tamper-evident stream is the authoritative source for revocation, origin-check-failure, and
secret-leak-blocked evidence during incident review. Conformance: deleting or mutating any
security-audit record MUST be detectable via chain/sequence/checkpoint verification; an AHR
record's `security_audit_id` MUST resolve to a matching, signature-valid audit entry; and a
`revoke`/`origin_check_fail`/`SecretLeakBlocked` event removed from the AHR file MUST still
be present and verifiable in the audit stream.

#### Audit-sink availability (fail-closed for third-party grants)

The tamper-evident stream is only evidence if it is actually written. For a
`third_party_no_store` grant the audit sink is **on the critical path**: if the WORM
audit sink is **unreachable** (network partition, storage outage, checkpoint signer
down), the grant **fails closed** — new grant/relay/connector/tool-invoke actions that
would emit a security-audit record are **blocked** with a typed
`security_audit_unavailable` error rather than proceeding without an evidence record.
A protected action is authorized (☐ planned) only once the sink has acknowledged a
sequenced **intent** record for it; the action's outcome is appended under the same id
afterwards. A short bounded local durable buffer MAY hold **outcome** and revocation records
through a transient blip. It never authorizes an intent, because a record that exists only
there has no server-assigned sequence number, so its loss leaves no detectable gap.
Once the buffer is exhausted or its bound is exceeded, the session blocks rather than
dropping evidence. A revocation takes effect when it is decided and never waits for the
sink; its record waits in the same buffer, which keeps room for it. After a restart,
the buffer is sent first; an intent that still has no outcome is then recorded as
"outcome unknown". _Design choice, 2026-12-23._
Trusted local sessions (no third-party grant) MAY continue with a
`SecurityAuditDegraded` marker, since AHR remains their observability record; a
third-party grant MUST NOT.

#### Component signing-key lifecycle

Each emitting component (relay, recorder, connector, shield) signs audit records with
its **own key**, so the key lifecycle is part of the evidence guarantee:

- **Provisioning.** A component key is issued per component instance and bound to the
  component identity; the key inventory (see
  [Enterprise-Control-Plane.md §10 `key_inventory`](../platform/specs/Enterprise-Control-Plane.md))
  records the public key, component, validity window, and the epoch it was issued
  under. A record is only valid if its signing key was **active for that component at
  the record's sequence position**.
- **Rotation.** Keys rotate on a fixed cadence and on demand; rotation overlaps
  validity windows so in-flight records verify against either the old or new key, and
  the periodic signed checkpoints commit to the active key set so verifiers learn the
  new key from the chain, not out of band.
- **Revocation.** A compromised or retired key is revoked with an effective sequence
  position; records signed by a revoked key **after** its revocation position fail
  verification, while records signed **before** it remain valid (so revocation does
  not retroactively invalidate honest history).
- **Compromise recovery.** On suspected key compromise, the component key is revoked,
  a fresh key is provisioned, a checkpoint is co-signed with the new key set, and the
  affected sequence range is flagged for re-verification. Because sequence numbers are
  server-assigned and the chain is checkpoint-anchored, an attacker holding a
  compromised component key cannot forge records outside the window bounded by the
  most recent signed checkpoint.

### Snapshot Trigger Policy

Not every filesystem change warrants a snapshot. Snapshots correspond to
**top-level tool executions** — one snapshot per tool call, taken after
the tool completes all of its side effects.

#### Hook-Based Agents vs Shim-Based Detection

Some agents (notably Claude Code) support hooks that explicitly signal
snapshot points by calling `ah agent fs snapshot`. Other agents don't
have hooks, so the command trace shim must detect when to snapshot.

**When hooks are available (e.g., Claude Code's `PostToolUse` hook):**

- The **hook signal** is the authoritative snapshot trigger. When
  `ah agent fs snapshot` is called, create the snapshot.
- The **shim is NOT used as a snapshot trigger** — it still runs to
  capture command output, exit codes, and file write metadata, but
  it does not create snapshots.
- This avoids double-snapshotting and ensures the snapshot is taken
  at exactly the point the agent considers the tool execution complete.

**When hooks are NOT available (agents without hook support):**

- The **shim acts as the snapshot trigger** — it detects the top-level
  tool execution completion (process exit for `runCmd`, file close for
  `writeFile`) and triggers the snapshot.
- The shim must distinguish **top-level tool executions** from transitive
  child processes (see below).

#### Top-Level vs Transitive Executions

A single tool call may spawn many child processes and modify many files.
Only ONE snapshot should be taken — at the end of the top-level tool
execution, not for each transitive operation.

**Example: Claude Code runs `Bash` tool with `npm test`**

```
Bash("npm test")
  └─ npm
     ├─ node (jest)
     │   ├─ writes test-results.xml
     │   ├─ writes coverage/lcov.info
     │   └─ spawns worker processes
     └─ writes node_modules/.cache/...
```

All of these file writes and process spawns are transitive — they are
side effects of the single `Bash("npm test")` tool call. The snapshot
should be taken when `npm test` exits, not for each file write.

**How the shim identifies top-level executions:**

The shim tracks the process tree. The top-level execution is a **command** as
the Anti-Halting Monitor defines one (`specs/Agent-Anti-Halting.md` § "Live
command execution: the monitor in the recorder", "What a command is" and "Who
the agent is"): a shell invoked on a command string (`bash -c`, `sh -c`,
`zsh -lc`, `cmd /c`, `pwsh -Command`, also behind a wrapper such as
`sandbox-exec … -- bash -lc`) that an agent-side process starts, outside the
tree of another command, and not one of the agent's internal shells. The
project keeps one definition of a command: the recorder's snapshot trigger and
its `ah.command_exec` spans (`specs/OpenTelemetry-Observability-Export.md`)
select the processes the monitor selects, by the same rule and the same
implementation, whether or not the session runs the monitor.

That rule finds the agent below Agent Harbor's own launch. A process is not the
agent's command, and its exit takes no snapshot, when it is:

- the recorded command, whether the recorder starts it or the command
  supervisor the recorder starts to own it does (`ah_proc_contain::command_supervisor`),
  and whatever its program is — `ah <agent>` itself, the `.ah-wrapped` binary a
  Nix-installed `ah` runs, the agent recorded directly;
- a process an Agent Harbor launcher marks as the agent or its launch wrapper
  with `AH_AGENT_LAUNCHED_BY` (`ah <agent> --no-record`, the `sh -c`
  stdin-prompt wrappers, the request-capture launcher, every ACP launch), and
  every process between it and the recorder: a launch wrapper taken for a
  command before the agent appeared stops being one, and its end takes no
  snapshot and closes no span;
- anything else an agent-side process starts that is not a command-string
  shell: the agent's runtime however it is shaped, and the helpers it runs
  directly;
- one of the agent's internal shells (Agent Harbor's own hooks, the hooks the
  agents mark, shell-environment snapshots and probes, a package runner's
  script).

What the monitor later stops watching because of what a command does — a
command whose output turns out to be JSON-RPC (an MCP or language server the
agent launched through a shell), one running `ah agent notifications` — is about
stall detection, not about what a command is: such a command still takes its
snapshot and has its span when it ends.

So an agent that runs a program without a shell, as a tool call, takes no
command-trace snapshot for it; the agent's hooks or its tool-result events are
the trigger for such tools. _Operator decision (2026-11-11, recorded by the
UX hunt's manager): snapshots follow the Anti-Halting Monitor's definition of
a command, so the project keeps one definition. Until then this section
selected the process "spawned directly by the agent", which the recorder read
as a direct child of the process it started: under the command supervisor and
`ah <agent>` that was the agent itself, so none of the commands of an
ah-launched agent took a snapshot and the agent's own exit took one._

When a command exits, the shim does not wait a fixed
grace period — a fixed delay both over-waits the common case and under-waits a
slow one. Instead it waits for **quiescence** of the tool's side effects:

1. **Process-group / tree exit** — every process in the top-level execution's
   process group / tracked subtree has exited (no still-running transitive child
   can issue further writes).
2. **Workspace fd close** — no descriptor into the workspace opened by the subtree
   remains open (all writers have closed their files).
3. **Filesystem settle window** — the workspace file-change stream
   (`inotify` on Linux, `FSEvents` on macOS, the equivalent watcher elsewhere) has
   been **silent for a short settle window**, so buffered/late writes have landed.
4. **Bounded timeout** — if quiescence is not reached within a bounded upper limit,
   the snapshot is taken anyway and marked **partial/best-effort** (below).

When these conditions hold (or the bounded timeout fires), trigger ONE snapshot.

**Detached writers.** A process that **double-forks / detaches** from the tool's
process group can outlive step 1 and keep writing after the snapshot. When the shim
detects a detached writer still holding a workspace fd (or the bounded timeout fired
before quiescence), the resulting `RecSnapshot` is marked
`quiescence: "partial"` (best-effort), and the fusion layer **allows a follow-up
snapshot** for the same tool execution when the detached writer finally quiesces,
rather than silently capturing a torn filesystem state.

The `parent_pid` field in `CommandStart` events, with the environment the shim
reports with each start (where `AH_AGENT_LAUNCHED_BY` and the agents' internal
shell marks are read), enables this: the recorder knows which process is the
root of the tool execution tree.

**How hooks avoid this problem:**

With hooks, the agent itself decides when to call `ah agent fs snapshot`.
Claude Code calls it in `PostToolUse`, which fires after the tool handler
returns, so the shim does not have to find the top-level execution or wait
for its tree. A handler can return while a process it started keeps running,
and other tool executions of the session can overlap it; the shim still
tracks both, and a hook-triggered snapshot taken while either holds a
workspace descriptor is marked `quiescence: "partial"` as a shim-triggered
one is.

#### File Edit Scope — Workspace-Only Snapshots

When the agent directly modifies files (e.g., Claude Code's `Write` or
`Edit` tools), snapshots should only be taken for files **within the
workspace directories**. File edits outside the workspace (e.g., writing
to `/tmp`, modifying config files in `$HOME`) should not trigger snapshots
because:

1. The snapshot captures workspace filesystem state — files outside the
   workspace are not included in the snapshot
2. Temporary files, caches, and config modifications are not part of the
   meaningful session state that needs time-travel support

The shim (or hook) should check whether the modified file path is within
the workspace root before triggering a snapshot. The workspace root is
provided to the recorder at session start.

#### Summary of Snapshot Trigger Rules

| Agent Has Hooks?           | Trigger Source                      | Shim Role                                       | Transitive Handling                                           |
| -------------------------- | ----------------------------------- | ----------------------------------------------- | ------------------------------------------------------------- |
| Yes (Claude Code)          | `ah agent fs snapshot` from hook    | Capture output/exit codes only, NO snapshots    | Hook fires once per tool, inherently correct                  |
| No (Codex, OpenCode, etc.) | Shim detects top-level process exit | Capture output/exit codes AND trigger snapshots | Shim tracks process tree, snapshots only for a command's exit |

| File Location                                           | Snapshot? |
| ------------------------------------------------------- | --------- |
| Within workspace directories                            | Yes       |
| Outside workspace (e.g., /tmp, $HOME/.config)           | No        |
| Agent's own session file (e.g., ~/.claude/projects/...) | No        |

### Snapshot Indicator Positioning

The `RecSnapshot` record stores two pieces of positioning information:

1. **`anchor_byte`** (u64) — PTY byte offset that determines what's
   currently on screen in the terminal. Used for terminal state replay.

2. **`indicator_line`** (u32) — the line number in the terminal output
   where the snapshot indicator should be drawn. Computed by the fusion
   layer when writing the record, by examining the terminal state at
   `anchor_byte`.

The indicator line is computed by searching the terminal output around
`anchor_byte` for the visual boundary that corresponds to the tool
execution — e.g., the line showing "Running: npm test" or the tool
call's output header.

During TUI replay, the renderer draws a snapshot marker (e.g., a thin
horizontal line with the snapshot ID) at `indicator_line`. This is more
precise than computing it from `anchor_byte` alone because the fusion
layer has context about which event triggered the snapshot.

### Sub-Agent Detection via Session Files

Sub-agents (e.g., Claude Code's `Task` tool) are detected by the session
watcher, not the LLM proxy. The session file contains:

- A `tool_use` entry with `name: "Task"` and a unique `tool_use_id`
- Subsequent entries that belong to the sub-agent's conversation
  (identified by `parentUuid` threading or `isSidechain` flag)
- A `tool_result` entry with the matching `tool_use_id` when the
  sub-agent completes

The session watcher tracks active `Task` tool calls and emits:

- `SubAgentStart { sub_agent_id: tool_use_id, description }` when
  the `Task` tool_use is observed
- Inner events wrapped in `SubAgent { sub_agent_id, inner_event }`
  for entries within the sub-agent's conversation branch
- `SubAgentEnd { sub_agent_id, result }` when the matching
  `tool_result` arrives

This works for all agents that use a sub-agent tool:

- **Claude Code**: `Task` tool with `parentUuid` threading
- **Codex**: Nested `function_call` entries
- **Other agents**: Agent-specific sub-agent mechanisms (documented in
  `specs/3rd-Party-Agents/*-Recording-Notes.md`)

The sub-agent ID is the tool_use_id of the `Task` call, which is a
stable, unique identifier. Multiple parallel sub-agents each have
their own tool_use_id.

### Agent-Specific Considerations

| Agent       | Session File Format                            | Tool Use ID Available                                      | Sub-Agent Mechanism                   | Timing Characteristics                                                                                                                                                                                                                                                  |
| ----------- | ---------------------------------------------- | ---------------------------------------------------------- | ------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code | JSONL with `parentUuid` threading              | Yes (`tool_use_id` on entries)                             | `Task` tool, `isSidechain` flag       | Written in per-turn BATCHES whose flush order is not stable: 2.1.272 has been observed writing the whole post-response batch before the whole pre-response batch. Causal order is the `parentUuid` chain and the watcher restores it (see the monotonic-ordering rule). |
| Codex       | Rollout JSONL                                  | Yes (`id` on function_call entries)                        | Nested function_call                  | Session file updated after tool completion                                                                                                                                                                                                                              |
| OpenCode    | Multi-file JSON (1.1.x)                        | Yes (`tool_call_id` on tool messages)                      | None currently                        | Session files updated periodically                                                                                                                                                                                                                                      |
| Goose       | JSONL with `toolRequest`/`toolResponse`        | Yes (`id` on toolRequest)                                  | None currently                        | Session file updated per-turn                                                                                                                                                                                                                                           |
| Grok Build  | JSONL (`chat_history.jsonl` + `updates.jsonl`) | Yes (`tool_calls[].id` / `tool_call_id`; ACP `toolCallId`) | `session_kind: "subagent"` child dirs | `updates.jsonl` streams during turn; `chat_history.jsonl` appends post-tool batch (fusion: expect shim-before-file ordering)                                                                                                                                            |
| Muse Code   | JSONL `session.jsonl` (records + frames)       | Yes (`tool_calls[].call_id` / `tool_call_id`)              | `subagent/<uuid>/session.jsonl`       | Appended record by record during the turn: tool calls committed before they run, results as one batch after them. Recorder wiring: campaign M9                                                                                                                          |

All agents write tool_use_id in their session files, so the correlation
key is universally available. The timing of session file updates varies,
which is why the fusion layer must handle both orderings.

### Monitoring Modes and Capabilities

> ☐ **Remote mode.** A remote-mode launch (a remote LLM proxy) records no
> request capture on the device today: its device relay forwards the agent's
> TLS unopened. [Unified-Capture-Path.md](Unified-Capture-Path.md) (UCP-REQ2)
> requires the same request-capture notifications, and so `event_fusion:
"full"`, in remote mode as in local mode.

Agent Harbor treats monitoring as a first-class launch capability. Direct
agent launchers (`ah claude`, `ah codex`, `ah agent start`, etc.) should run
with monitoring enabled by default. Users can disable it explicitly with
`--no-monitoring`, but that mode is not an equivalent execution mode: it is a
documented degraded-capability profile.

Monitoring enabled means Agent Harbor may use the command-trace/interpose
shim, a local TLS MITM endpoint, provider-specific trust injection, the LLM
API proxy notification socket, session file watchers, and snapshot hooks as
needed for the selected agent. The public CLI contract is boolean: monitoring
is either enabled or disabled. The implementation may choose the best
transport internally and should not expose `mitm` as a required user-facing
mode selection.

In the current integrated path, direct launchers create a recorder-visible
notification socket, and `ah agent start --agent <supported-agent>` can wrap
the final third-party agent process in `llm-api-proxy raw-tls-mitm-launch` when
that socket is present.
The wrapper uses connect redirection plus process-scoped CA injection, so the
agent continues to target its normal production provider host while Agent
Harbor observes plaintext and emits semantic request-capture notifications.
When a custom backend is configured for tests, the MITM routes only recognized
LLM inference endpoints to that backend and forwards non-LLM or unknown
provider traffic to the original upstream.

#### Provider routing policy (normative): connect-redirect + CA injection, never base-URL override

For **every** agent, the production monitoring path is transparent capture:
the command-trace/interpose shim redirects the agent's outbound `connect(2)`
for provider socket addresses to Agent Harbor's loopback TLS MITM, and the
agent trusts the MITM leaf via **process-scoped CA/trust injection**
(`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, or the runtime's equivalent). The
agent is otherwise unmodified: it keeps targeting its **normal production
provider host** (e.g. grok Build's `api.x.ai` / `cli-chat-proxy.grok.com`,
cursor's `api2.cursor.sh`) and runs its normal auth/bootstrap/service flows.
We change only the agent's certificate-trust handling to accept our MITM cert —
nothing else.

Setting the agent's **native LLM base-URL override** (`ANTHROPIC_BASE_URL`,
`OPENAI_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`, `CURSOR_API_ENDPOINT`,
`GROK_*_BASE_URL`, `--llm-api`, …) is **NOT** the production path and is
discouraged: official overrides **alter third-party agent behavior** — clients
skip auth/bootstrap flows, switch provider modes, or disable normal service
traffic when pointed at a custom endpoint (and some, like grok 0.2.82 and
cursor, silently ignore the override and dial their real endpoint anyway). The
override path exists only as a simple, deterministic **fallback** for
credential-free local tests; it is a documented non-goal as a production
mechanism.

**Hermetic tests MUST use the connect-redirect + CA-injection path** (routing
recognized inference endpoints to a local backend) and **MUST NOT reach
production providers.** An agent that reaches a real provider host — or that
hangs waiting on a real endpoint because an override was silently ignored — is
a mis-wired cell, not a load problem: it means the transparent MITM path was
not engaged. The mechanism, per-runtime trust-injection knobs, and per-agent
transport selection are specified in
[LLM-Request-Capture.md](LLM-Request-Capture.md) (§Non-goals, §Transparent
interpose/MITM path, §Process-Scoped Trust Injection).

Monitoring disabled means the agent should still launch and behave like the
underlying third-party CLI, but features that depend on traffic observation or
tool-boundary notifications must be reported as unavailable rather than
silently producing partial data.

Each recorded AHR session includes a monitoring/capability summary event, for
example:

```json
{
  "monitoring": {
    "enabled": true,
    "transport": "transparent-mitm-or-proxy",
    "llm_request_capture": true,
    "token_usage_source": "provider-response",
    "tool_boundary_source": "llm-proxy+session-file",
    "snapshot_indicators": true,
    "event_fusion": "full",
    "secret_shielding": "full"
  }
}
```

When monitoring is disabled, equivalent metadata should make the degraded
state explicit:

```json
{
  "monitoring": {
    "enabled": false,
    "transport": "none",
    "llm_request_capture": false,
    "token_usage_source": "none",
    "tool_boundary_source": "session-file-if-available",
    "snapshot_indicators": false,
    "event_fusion": "session-files-only",
    "secret_shielding": "off"
  }
}
```

The `secret_shielding` field reports Outbound Secret Shielding posture for the
session: `full` (active and every request scanned), `degraded` (`on` mode
forwarded a body it could not fully scan, or the pattern backstop was disabled),
or `off` (shielding disabled, or monitoring disabled so the proxy is not in
path). See [Outbound-Secret-Shielding](Outbound-Secret-Shielding.md).

This capability model is used by UI code and tests to distinguish expected
degradation from regressions. A recording can carry more than one capability
event: the recorder supersedes the one it wrote at start when the session's
evidence differs, for example when request capture was requested but no capture
proxy ever attached. The last one is authoritative
([LLM-Request-Capture.md § Monitoring Capability Model](LLM-Request-Capture.md#monitoring-capability-model)). For example, snapshot indicators being absent
under `--no-monitoring` is valid only if the session metadata says that
snapshot indicators were unavailable for that mode.

**`--no-monitoring` and degraded monitoring are FORBIDDEN for third-party BYOS grants
(round-3 R3).** A third-party grant depends on the monitoring/shielding data plane for its
security evidence — `SecretShielded`/`SecretLeakBlocked` records, the tamper-evident
security audit stream, and request-capture-derived usage/budget enforcement. Disabling or
degrading monitoring would silently remove that evidence and let budget/usage enforcement
degrade. Therefore a **grant-type invariant** is enforced **after config merge** and is
**not** overridable by CLI flags (including `--no-monitoring`), repo/repo-user config, or
environment variables:

```
third_party_grant  ⇒  monitoring.profile        == "third_party_no_store"
                  AND  monitoring.enabled        == true
                  AND  secret_shielding          == "full"      # strict / fail-closed; NOT "degraded", NOT "off"
                  AND  event_fusion              == "full"      # un-degraded
                  AND  llm_request_capture       == true
                  AND  capture_guard_verified    == true        # egress capture self-test passed
```

The invariant requires **effective shielding `full`** (fail-closed/strict) and
**un-degraded monitoring**, not merely "shielding on". A `degraded` posture is as
forbidden as `off`, because a degraded scan or a monitoring gap silently drops the
security evidence the grant depends on. Any unscannable body, missing shim/route,
egress-capture bypass, or `degraded`/`SecretShieldDegraded` event for such a grant
MUST **fail launch or block the offending request** with a typed error, never run.

A third-party grant launched with `--no-monitoring`, a `monitoring.enabled == false`
profile, any monitoring profile other than `third_party_no_store`, or with
`secret_shielding` / `event_fusion` at anything other than `full` (from any scope) MUST
**fail launch** with a typed `third_party_monitoring_required` error rather than run
degraded; an individual request that degrades mid-session (unscannable body, capture
bypass, budget-reservation failure) is **blocked** with its typed error rather than
forwarded. This mirrors the third-party spec's floor (see
[Third-Party-Web-Integration.md → Data handling, no-store, and redaction](../platform/specs/Third-Party-Web-Integration.md#data-handling-no-store-and-redaction)
and its [policy floor](../platform/specs/Third-Party-Web-Integration.md#third-party-grant-policy-floor-non-overridable))
and the Outbound-Secret-Shielding rule that `strict` mode is incompatible with
`--no-monitoring`. Conformance: a third-party grant with `--no-monitoring` or a degraded
monitoring profile fails launch; a non-third-party session is unaffected.

### LLM Request Capture Dependency

AHR event fusion consumes provider-normalized LLM request observations. The
transport, trust-injection, routing, and provider parsing design for producing
those observations lives in `specs/LLM-Request-Capture.md`.

The boundary between the two specs is:

- **LLM request capture** observes third-party agent provider traffic, routes
  known inference endpoints when a custom backend is configured, forwards
  non-LLM provider traffic to the original upstream, extracts tool-use,
  tool-result, request metadata, and token usage, and emits semantic
  notifications.
- **AHR event fusion** receives those semantic notifications and correlates
  them with PTY bytes, command traces, snapshot creation, native session files,
  and sub-agent boundaries before writing AHR records.

This separation keeps request-capture mechanics independent from the ordering
and correlation rules of the recorder.

### Implementation Location

The fusion layer should be implemented in the **passthrough recorder**
(`crates/ah-recorder/src/passthrough_recorder.rs`) because it already:

- Owns the AHR writer (writes `RecData`, `RecSnapshot` records)
- Receives snapshot notifications from the snapshot daemon
- Has access to the PTY byte stream for offset tracking
- Runs in the same process as the session watcher

The recorder would gain a new component: `EventFusionBuffer` that:

1. Receives expected events from the LLM proxy notification socket
2. Receives session file events from the session watcher
3. Receives snapshot creation notifications
4. Correlates them using tool_use_id (or fallback keys)
5. Writes `RecSnapshot` and `RecAgentEvent` records to the AHR writer
   in the correct order

### Testing Strategy

The fusion algorithm should be tested at three levels:

1. **Unit tests** for the `EventFusionBuffer`:
   - Both orderings (session event before/after snapshot)
   - Parallel sub-agents with interleaved events
   - Missing correlation (event without snapshot, snapshot without event)
   - Timeout behavior (event never arrives)

2. **Integration tests** with mock sources:
   - Feed events from simulated LLM proxy, session watcher, and snapshot
     daemon at controlled timestamps
   - Verify the AHR file contains records in the correct order
   - Verify snapshot anchor_byte and indicator_line values
   - Verify proxy/MITM plaintext captures populate `LlmRequest.usage`,
     including raw provider usage JSON and provider-specific token counters
   - Verify the request-capture layer follows
     `specs/LLM-Request-Capture.md`: known inference endpoints can be
     routed to custom backends, while non-LLM provider requests are forwarded
     to the original upstream.

3. **E2E tests** with real agents:
   - Run every supported local agent through deterministic scenarios with
     official configuration overrides still available as a fallback path.
   - Run every supported local agent through the transparent interpose/MITM
     path against local provider-shaped TLS upstreams and local custom LLM
     backends. These tests must not call production LLM providers.
   - Verify the AHR file has correlated snapshots, `LlmRequest` records,
     token usage, tool-use/tool-result boundaries, and session-file-derived
     events where the agent exposes native session files.
   - Verify the paginated events API returns sub-agent events correctly.
   - Verify replay to a specific snapshot shows the correct session state.
   - Verify non-LLM provider traffic is forwarded to the original test
     upstream instead of the custom LLM backend.
   - Verify `--no-monitoring` launches the same agents but records an explicit
     degraded capability profile and does not claim snapshot indicators,
     traffic capture, or full event fusion are available.

Live-provider smoke tests remain manual because they depend on local
authentication state, provider availability, and paid subscription/API budget.
The `just test-mitm-*` targets are the appropriate developer-operated checks
for installed third-party clients. Automated no-provider coverage now includes
`transparent_request_capture_ahr_matrix_records_llm_requests`, which exercises a
Claude/Codex/Cursor/Gemini/OpenCode/Grok-shaped transparent-capture matrix through
`ah agent record` and verifies provider-shaped upstream pass-through,
custom-backend inference routing, AHR `LlmRequest` persistence, and normalized
provider token usage. The companion `--no-monitoring` AHR regression verifies
the explicit degraded capability profile. The real-agent snapshot indicator
suite now has matching transparent request-capture variants for Claude, Codex,
Cursor, Gemini, OpenCode, and Grok; each one requires the final AHR recording to
advertise full monitoring and persist a token-usage-bearing `LlmRequest`.
Equivalent transparent variants run through
`ah agent record -- ah agent start --agent <agent> ...` so the legacy launch
surface is covered by the same AHR/request-capture assertions.
for live Claude Code, Codex, Cursor, Gemini, OpenCode, and similar clients;
they should not become ordinary CI-gating tests.

## References

- `crates/ah-recorder/src/format.rs` — AHR binary format (RecSnapshot, RecAgentEvent)
- `crates/ah-recorder/src/passthrough_recorder.rs` — recorder that would host the fusion layer
- `crates/ah-agents/src/session_watchers/` — per-agent session file parsers
- `crates/llm-api-proxy/src/notification_socket.rs` — expected event protocol
- `crates/ah-core/src/observed_events.rs` — ObservedEventTimeline (target of fusion output)
- `specs/3rd-Party-Agents/*-Recording-Notes.md` — agent-specific session file formats
- `specs/LLM-Request-Capture.md` — LLM request capture, routing, trust injection, and provider parsing
- [SC8-In-VM-Recording.md](SC8-In-VM-Recording.md) — the milestone that wires this fusion pipeline into the in-VM recorder; SC17 extends it with MITM + trace-shim observers
- [Command-Execution-Tracing.md](Command-Execution-Tracing.md) — the shim that produces `CommandExecuted` events the fusion buffer correlates with `LlmRequest`

## Related Specifications

- [Cloud-Session-Event-Capture.md](Cloud-Session-Event-Capture.md) (`CACP-REQ1..6`): writes normalized remote cloud-session and web-chat events into `events.ahr` through `AhrEventWriterRegistry` so cloud sessions share the same replay and WebUI SSE delivery path as locally fused sessions.
