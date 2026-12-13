# Process Memory Bounds

> **Status:** areqs PMB-AREQ1..3 stated by the operator on 2026-11-23
> (relayed from the operator-side managers with the AH-MEM-CAP brief);
> PMB-AREQ4 relayed on 2026-11-25 with the placement brief; PMB-AREQ5
> relayed on 2026-12-03 with the AH-WRAPPER-ARENAS brief. PMB-AREQ6
> approved by the operator on 2026-12-08 (relayed by agent-upgrades), with
> § [Escalation of the recorder](#escalation-of-the-recorder-pmb-areq6) ☐
> not implemented yet.
> Design: § [Bounded structures](#bounded-structures) ✓ terminal parser OSC
> limit, ✓ the screen model's focus-reporting scan, ✓ the terminal link
> scanner's line and re-scans, ✓ the size of its emissions, ✓ the
> [terminal output scanners](#terminal-output-scanners)' byte and item caps
> (☐ predictive echo, `ah-cli`), ☐ per-command sets; § [The memory guard](#the-memory-guard) ✓
> implemented for the agent wrappers, `ah agent record` and the daemon;
> § [The allocator's arenas](#the-allocators-arenas) ✓ implemented.

Namespace `PMB`. Applies to every long-lived `ah` process: the agent wrappers
(`ah claude`, `ah codex`, … — the recorder and the `--no-record` launcher it
starts, [ah-agent-record.md](ah-agent-record.md)) and the daemon
(`ah daemon`, [Auto-Daemonization.md](Auto-Daemonization.md)).

## Problem

On 2026-11-23 three hosts lost service to `ah` processes that grew without
limit:

- nixos-ci-bare-002: an `ah claude` wrapper up 27 h held 15.5 GB resident, a
  user-level `ah daemon` up 67 min held 8.8 GB; with builds on top the host
  thrashed (load 663, PSI `some` 92 %).
- xps-nixos: a 6.4 GB daemon; on 2026-11-24 the kernel killed it at 6.7 GB
  after it had wedged the 30 GB host for ten hours, and its successor reached
  7.4 GB in 4 h.
- nixos-ci-bare-004: the recorder of an `ah claude` wrapper (pin 24.1,
  agent-harbor `4b3c1a2f6c`) up 12 h reached 8.7 GB resident plus 36 GB of
  swap, drove the host to 82 of 95 GB swap at load 94, and was killed by the
  kernel OOM killer (total-vm 53.7 GB).

Nothing in the process noticed: it kept growing until the host, not the
process, failed.

## Authoritative Requirements

### PMB-AREQ1: No wrapper or daemon grows without bound `[status:partial]`

No agent wrapper and no daemon holds memory that grows with the volume of
input it has processed or the time it has run. Every structure that
accumulates input has a bound and a documented policy for what happens at the
bound (drop, spill to disk, or evict).
_Why:_ the operator's requirement after the 2026-11-23 incidents (§ Problem).
_Observed by:_ an allocation- or RSS-budget test per bounded structure that
fails when the bound is removed (§ [Bounded structures](#bounded-structures)).
_Partial:_ the terminal parser's OSC buffer and the daemon's reading of a
session's recording for upload, the structures that grew in the incidents, are
bounded, as are the screen model's focus-reporting scan, the terminal link
scanner's line, re-scans and emissions, and the other
[terminal output scanners](#terminal-output-scanners) but predictive echo;
predictive echo's escape-sequence buffers (`ah-cli`) and the per-command sets
of § [Other structures](#other-structures) are not yet.

### PMB-AREQ2: No wrapper or daemon takes a host down `[status:implemented]`

Whatever a defect makes a wrapper or the daemon allocate, the process itself
stops it before the host runs out of memory or thrashes swap. Each process
watches its own memory against a cap that is configurable and has a sane
default relative to the host's memory. On a breach it first sheds what it can
free, logs loudly, and as a last resort exits cleanly so the supervisor or
relaunch path can start it again. The recorder (`ah agent record` and the
recording wrapper) is the exception PMB-AREQ6 states: its last resort is to
restart in place, then to detach, and it never ends its agent.
_Why:_ the operator's requirement: an unbounded structure nobody has found
yet must cost one process, never the host. _Observed by:_ the memory guard's
tests (§ [Key Integration Tests](#key-integration-tests)): a process held
above its cap sheds, then exits cleanly within its grace period.

### PMB-AREQ3: A capped exit keeps the session's transcript `[status:implemented]`

When the guard ends a wrapper, or restarts or detaches a recorder
(PMB-AREQ6), the agent's own conversation transcript and the AH recording stay
complete up to the exit, the restart (the next generation continues the
recording) or the detach marker, so the session can be resumed (`--resume`)
and replayed.
_Why:_ the operator's requirement: recovering a session must not cost its
history. _Observed by:_ the wrapper exit test: the recorder's own guard stops
it through its `SIGTERM` path, the stand-in agent is asked to stop (it
receives `SIGTERM`), and the recording holds the agent's output up to its
last line. A process that does not finish that stop within its grace period
is exited without it (§ [Escalation](#escalation) step 3); what that can lose
is stated there.

### PMB-AREQ4: The kernel caps the daemon however it was started `[status:partial]`

On Linux, the per-user daemon an `ah` command starts on demand (the
`ah daemon serve --daemon-child` spawn, [Auto-Daemonization.md](Auto-Daemonization.md)
AD-AREQ7) and the successor a hot upgrade starts
([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)) run in a cgroup of their
own, never in their spawner's, and that cgroup carries a memory limit for the
daemon. Where no systemd user manager answers, the spawn falls back to the
detached child it starts today, and the guard (PMB-AREQ2) is the only cap.
When several wrappers spawn at once, one daemon starts and the others use it.
_Why:_ the operator's requirement after the bare-001 placement finding
(2026-11-25): a daemon that an `ah claude` started stayed in that wrapper's
20 GB transient scope, so no daemon cap applied there, and a daemon restarted
under a capped scope lost the race to 58 wrappers that respawned it. On macOS
launchd already places the daemon. _Observed by:_ the spawn test
(§ [Key Integration Tests](#key-integration-tests)): the daemon an on-demand
spawn starts has a `/proc/<pid>/cgroup` different from its spawner's, its
unit's `MemoryMax` is the one § [Placement](#placement) gives, and with no user
manager the daemon still starts.

### PMB-AREQ5: A wrapper bounds its allocator's arenas, and only its own `[status:implemented]`

On Linux with glibc, every long-lived `ah` process, the agent wrappers
included, limits glibc's `malloc` to a small fixed number of arenas
(`M_ARENA_MAX`) before it starts its async runtime or any other thread.
Elsewhere the limit is not set. The agent a wrapper launches does not get
the limit: `ah` sets no `MALLOC_ARENA_MAX` and adds none to the agent's
environment.
_Why:_ the agent-upgrades request after the bare-001 finding (2026-11-29,
issue branch `issue/daemon-rss-2026-11-29`, Finding 3): an `ah claude`
wrapper (0.6.17) held 5.49 GB resident after 15 h, all of it anonymous heap
and about 4 GB of it in 62 glibc arena heaps of 64 MiB across 56 threads.
The other wrappers on that host held 0.45 to 0.69 GB. The agent is a
separate program with its own allocator needs, so the wrapper's limit is not
the agent's.
_Observed by:_ `crates/ah-cli/tests/wrapper_malloc_arenas.rs`
(§ [Key Integration Tests](#key-integration-tests)).

### PMB-AREQ6: The recorder's own memory never ends its agent `[status:approved]`

When the recorder's memory guard acts on the recorder's own footprint, it
never signals the recorded agent or anything the agent started. It sheds its
own recording work, then restarts itself in place, and as a last resort
detaches: it finishes the recording with a `recorder_detached` marker and
leaves the agent running, unrecorded. The agent's process tree, its terminal
and its builds keep running. The cap stays as it is (the smaller of 25 % of
available memory and 8 GiB). The daemon's guard keeps its own escalation
(§ [Escalation](#escalation)).
_Why:_ the operator's decisions of 2026-12-08 on issue
`2026-12-04-the-recorders-memory-guard-ends-the-whole-agent-session-when-its-agent-builds`
(relayed by agent-upgrades): the recorder's guard stopped whole agent
sessions while their agents built (on nixos-ci-bare-003 and elsewhere,
voice-mgr's notification-routing session again on 2026-12-08), though the
recorder's growth was its own. Q1: the last resort is detach, never stop.
Q2: the agent is told through the class-1 kind `session.memory_pressure`
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § Delivery
policy). Q3: not for the daemon's guard, for now. The cap is unchanged
because the growth was the recorder's own unbounded structures: the events
it queued while the daemon was away (`DaemonSessionClient.pending`, bounded
in `2e8567ec45`, 0.6.22 on) and the Claude task ledger's tool-call inputs
(§ [Other structures](#other-structures), bounded 2026-12-10).
_Observed by:_ the recorder tests of
§ [Key Integration Tests](#key-integration-tests) (planned).

## Bounded structures

Serves: PMB-AREQ1.

### Terminal parser OSC payload

Every terminal model in `ah` is a `vt100::Parser` (the recorder's
`TerminalState`, keyframes, the screen gutter and snapshots, the headless pane
filter, the daemon's agent-screen collector, …). `vt100` parses with `vte`,
which with its `std` feature buffers the payload of an OSC sequence
(`ESC ]` … `BEL`/`ESC \`) in a `Vec` with no limit. An OSC ends only at `BEL`,
`ESC`, `CAN` or `SUB`, so a stray `ESC ]` followed by output that holds none
of them (a binary written to the terminal, plain text from a test) made every
parser of the process buffer that output for as long as it lasted. Measured on
pin 24.1: an `ah claude` recorder whose agent wrote `ESC ] 0 ;` and then plain
text at full speed grew from 628 MB to 2.9 GB in 80 s (~33 MB/s, more than
the agent wrote, because several parsers buffer the same bytes); the same
volume of random bytes or of plain text without the opening left it flat.

**Bound and policy.** Agent Harbor's `vt100` fork
(`blocksense-network/vt100-rust`, branch `agent-harbor`) keeps at most
`vt100::OSC_PAYLOAD_LIMIT` (64 KiB) payload bytes of one OSC sequence, the
policy `vte` itself applies in its bounded (`no_std`) build: payload bytes past
the limit are dropped, a `;` past it opens no parameter, the sequence still
ends where the stream ends it and is dispatched with the bytes kept. The
parser's state outside the OSC is unaffected. `vte` drops an `ESC` in one
partial-UTF-8 case (a read that completes a character left incomplete by the
previous read and continues with `ESC` and an invalid byte), so a guard that
only followed `vte`'s transitions could take a later `]` for an OSC opening
`vte` never saw; the guard therefore drops a byte only after `vte` has been
seen to perform nothing on the payload so far (inside an OSC it performs
nothing until the sequence ends). A differential check against `vte`'s own
bounded parser, with random inputs fed in random reads, agrees on 24 million
inputs. `ah` consumes no OSC payload through
`vt100` (its `vt100::Callbacks` implementations, in `ah-recorder` and
`ah-mux-ah`, handle CSI queries only), so the limit changes nothing `ah`
shows.

### The screen model's focus-reporting scan

`ah_recorder::screen_snapshot::ScreenModel` pairs its `vt100::Parser` with a
scan of its own for focus reporting (`DECSET` / `DECRST 1004`), the one input
mode its screen snapshots restore that `vt100` does not model. Every
`ScreenModel` runs it: the recorder's session backlog, and in the daemon the
model of each session's terminal and the screen snapshots. The scan kept every
parameter of a `CSI ?` sequence until the sequence's final byte, two bytes per
`;`, so an agent writing `ESC [ ?` and then `;` for as long as it ran grew the
recorder and the daemon without limit, outside the sandbox's memory limit
(the daemon models every session's terminal, so one agent could take down the
hub that serves the others).

**Bound and policy.** The scan keeps no parameters: for the sequence it is in,
a count of the parameters read and whether one of them was 1004, a state of a
few fixed fields (a `Copy` type, so it cannot own an allocation). It reads at
most 32 parameters of one sequence, the limit of `vte`, `vt100`'s parser: past
it, the separators and digits of further parameters are read past, the final
byte still ends the sequence, and a 1004 among the first 32 still sets or
resets the mode, as `vte` keeps the first 32 parameters and `vt100` applies
them. So on a sequence of parameter digits and `;`, however long, the scan
and the modelled terminal agree; the sequences after an overlong one are read
as before. A sequence with any other byte before its final byte (a C0 control,
which `vte` executes without leaving the sequence; DEL or a byte from 0x80,
which it ignores; a `:`, which starts a sub-parameter) the scan gives up on, so
a 1004 written that way can be missed where `vt100` applies it
(`ESC [ ? 1 0 0 4 LF h`): a limit of the snapshot's fidelity, not of its memory.

### The terminal link scanner's line

`ah_recorder::link_resolver::TerminalLinkScanner` finds the file paths in a
session's terminal output for click-to-open: the recorder (`ah agent record`,
with click-to-open on, the default) and the daemon's executor run every PTY
byte of a session through one, and the daemon stores each of its emissions as
a session event. It kept the line being written, four bytes per character,
until its newline, so an agent that wrote one line without end grew the
recorder and the daemon without limit, outside the sandbox's memory limit; and
it re-scanned the whole line at every `\r`, so a long line followed by a flood
of `\r` cost work quadratic in the output (a 1 MiB line and 10 000 `\r`, ten
billion characters scanned) and one stored event per `\r`.

**Bound and policy.** The scanner keeps at most 4096 characters of a line
(`MAX_LINE_CHARS`, 16 KiB), escape-sequence bytes included: it does not strip
them, so a heavily styled line, or a full-screen frame drawn with cursor
movements and no newline, reaches the cap with fewer visible columns. A line
that outgrows it is dropped: none of it is kept, scanned or emitted until its
newline, and the byte offsets and line
indices keep counting through it, so the lines after it are anchored where
they are. A line is scanned only when it changed since its last scan: at its
newline, and at a `\r` once at least as many characters were written since its
last scan as it holds, so a re-scan is paid for by the output that redrew the
line. Each character of output pays for at most two scanned
(`TerminalLinkScanner::chars_scanned`), and each emission is the result of
such a scan: a bare `\r`, or a redraw that leaves the line as it was, emits
nothing. A redraw that rewrites only part of a line is emitted at the next `\r`
that completes a full redraw's worth of output, or at its newline. The daemon
gets this with a rebuild: its executor calls the same `push`.

**The size of an emission** (audit-mgr #680). The above bounds the number of
scans and emissions; what one emission holds is bounded by the scanner's
budgets (§ [Terminal output scanners](#terminal-output-scanners)). A path
token resolves to a target for every indexed file with its basename, so one
`mod.rs` in a large workspace resolved to thousands of targets: a span keeps
at most 32 targets, the best ranked, of at most 4096 path bytes each and
16 KiB together (`LINK_TARGET_BUDGET`), and the ranking selects them without
copying or fully sorting the other candidates. An emission keeps at most 64
spans, the leftmost, and 64 KiB of targets (`LINK_LINE_BUDGET`); once a span
does not fit, no later token of the line is resolved. Each target counts its
path and 96 bytes, each span 96 bytes, an upper bound of their JSON as the
daemon stores it. What the budgets leave out is counted in the emission's
`LineSpans::truncation`, its marker; the stored event's wire type has no field
for it yet, so the recorder logs it. Activity text, which has no line cap of
its own, is scanned in its first 1 MiB, for at most 1024 spans and 1 MiB of
targets (`LINK_ACTIVITY_BUDGET`, `LinkResolver::resolve_activity_text_bounded`).

### Terminal output scanners

Several components scan what an agent's terminal prints, outside the
sandbox's memory limit, and the agent controls that output (anything it
`cat`s or fetches included). Each kept or emitted an amount that grew with the
output (audit-mgr #680, #681): the dashboard's PTY line extractor kept a line
until its end and emitted every line of a 16 MiB chunk; the Copilot output
detector copied every line whole into an event, one event per line; the link
scanner's emissions grew with the workspace index; predictive echo kept an
escape sequence until its final byte.

**One rule.** Each scanner holds a budget, `ah_core::scan_budget::ScanBudget`:
the most bytes one item keeps (a line, an escape sequence, a target's path),
the most items one emission holds (the lines of a chunk, the events of an
output, the spans of a line, the targets of a span) and the most bytes one
emission holds. Its buffers and emissions are cut by that budget through one
shared helper, `BoundedBytes` for an item being accumulated and
`BoundedItems` for an emission, and what is cut is counted (`Truncation`) and
marked: a cut text item ends in `[...truncated]` (`TRUNCATION_MARKER`), and an
emission that left items out carries the marker `[...truncated] N <items>
(M bytes) left out`, as one more text item where the emission is text, as its
`truncation` field where it is structured.

| Scanner                                                              | Item bytes                                                  | Items per emission       | Emission bytes | Keeps                           |
| -------------------------------------------------------------------- | ----------------------------------------------------------- | ------------------------ | -------------- | ------------------------------- |
| PTY line extractor (`ah-core`, `local_task_manager.rs`)              | 4096 per line; a partial line keeps its first and last 4096 | 4096 lines per PTY chunk | 1 MiB          | the latest lines                |
| Link scanner, targets of a span (`ah-recorder`)                      | 4096 per path                                               | 32 targets               | 16 KiB         | the best ranked                 |
| Link scanner, spans of a terminal line (`ah-recorder`)               | 4096 characters per line                                    | 64 spans                 | 64 KiB         | the leftmost                    |
| Link scanner, activity text (`ah-recorder`)                          | its first 1 MiB is scanned                                  | 1024 spans               | 1 MiB          | the leftmost                    |
| Copilot output detector (`ah-agents`, `copilot.rs`)                  | 4096 per line                                               | 4096 events              | 1 MiB          | the latest events               |
| Copilot session watcher (`ah-agents`, `session_watchers/copilot.rs`) | 16 MiB per record                                           | — (records stream out)   | —              | every record within the cap     |
| Predictive echo (`ah-cli`, ☐ not landed)                             | 4096 per escape sequence                                    | —                        | —              | its head; its end still ends it |

A stream keeps its latest items, where the newest output (a TUI's status
line, a run's answer) is; a ranked list keeps its best, a line its leftmost
spans. The PTY line extractor's partial status line is a view of the screen's
last 4096 bytes, not an emission, and carries no marker: the status
classifier matches its start.

The Copilot session watcher reads Copilot's `events.jsonl`, where a tool's
whole output is one record. It frames the log with `CappedJsonlFraming`, over
the session watchers' shared capped parser (`IncrementalJsonlParser`), which
holds at most 16 MiB of one record (`COPILOT_RECORD_BUDGET`), half the 32 MiB
per line the other watchers frame with, and reads the log 64 KiB at a time. A
longer record is dropped as it arrives, up to its newline, since a cut JSON
value does not parse, and is counted as an entry parse failure at its offset,
with a message that starts with the marker. A watcher started at the end of
the log learns only the last 256 MiB of the history it skips, through the same
16 MiB cap, a slice at a time, instead of reading the file whole. The other
JSONL session watchers frame their logs with the same shared parser at
32 MiB per line, with a 256 MiB history window and a 256 MiB parse budget per
record (`JsonlFramingLimits::SESSION_WATCHERS`, whose table of the session
watchers' bounds is below). What they still hold without a bound is open
(SEC-681), each in its own issue:
`issues/2026-12-11-the-session-watchers-live-tail-has-no-total-cap.org`,
`issues/2026-12-11-each-session-event-keeps-its-own-copy-of-the-raw-record.org`,
`issues/2026-12-11-session-watchers-keep-per-session-state-that-grows-with-the-session.org`,
`issues/2026-12-11-the-grok-summary-and-opencode-storage-readers-read-files-whole.org`,
`issues/2026-12-11-the-session-file-import-scan-reads-a-line-without-bound.org`,
`issues/2026-12-12-the-opencode-watcher-holds-a-whole-pass-of-records-at-once.org`,
`issues/2026-12-12-the-session-import-loads-whole-sqlite-rows-of-native-stores.org`,
`issues/2026-12-12-session-discovery-holds-every-rows-fields-up-to-the-value-cap.org`
and
`issues/2026-12-12-an-antigravity-protobuf-record-decodes-into-far-more-memory-than-its-length.org`
(AntiGravity and Cursor protobuf records);
`issues/2026-12-12-the-session-watchers-hostile-tests-lack-cases-for-zcode-cursor-ide-and-agy-metadata.org`
tracks the hostile-stream cases ZCode, the Cursor IDE store and AntiGravity's
metadata blob still lack.

### The daemon's upload of a session's recording

The daemon uploads each session it records to the servers it reaches
(`crates/ah-server/src/direct_upstream.rs`, [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)):
batch by batch until the server holds the recording, then what the session
appends. It read and decoded the session's whole `events.ahr` on every upload
pass, about every half second while the session ran, to find the few records
not acknowledged yet. On xps-nixos (2026-11-24) a live Claude session had
recorded 435 MB (1.6 M records): the daemon decoded about 0.5 GB per pass, one
worker thread ran at 77 % of a core, and its heap rose at ~16 MB/s through a
pass and fell back by ~0.5 GB after it. Over four hours 7.2 GB of its 7.4 GB
resident memory sat in glibc's per-thread malloc arenas (170 regions of up to
128 MiB). The likely mechanism, not proven inside that process: each pass ran
on whichever runtime thread was free, and glibc keeps the memory an arena held
at its peak after it is freed, so every arena kept the largest pass it saw.

**Bound and policy.** The upload reads a recording incrementally
(`crates/ah-server/src/recording_tail.rs`): it keeps the offset of the first
block it has not read, the number of records before it, and what the records
read so far say of the session's lifecycle, and each pass decodes only the
blocks appended since, one at a time. A block its writer is still appending is
read by a later pass. A batch is read from the block that holds its first
record, found from the block the previous batch started in (from the file's
start when the server lost the session and it is sent again). A pass holds one
block (at most 256 KiB decoded, as `ah_recorder::writer` cuts them) and one
batch (`DirectUpstreamConfig::batch_records`, 256 records), whatever the
recording's length; nothing is dropped.

**The session's description.** Each pass also describes the session for its
registration with the server. The description takes the session's record only
(`SessionDetail::Registration` of `ah_rest_server::handlers::sessions::session_view`),
never its history. It used to take the API's full view, whose prompt-cache
warmth estimate reads the whole history the first time the tracker sees a
session: on bare-001 (2026-11-25) every pass that found a 913 MB recording's
estimate not yet installed decoded all of it, about 2 GB per decode, several at
once on different threads. RSS rose in 2–3 GB steps to 10.2 GB in 30 min. The
estimate itself reads one history per session at a time
(`CacheWarmthTracker::session_warmth`): a caller that finds a read under way
answers without an estimate rather than starting another.

### Other structures

The live terminal model keeps at most `LIVE_SCROLLBACK_LINES` (10 000) lines
of scrollback ([ah-agent-record.md](ah-agent-record.md) § 7.2). Structures that
grow per recorded command with a small constant per entry
(`AgentCommandTracker::seen_starts`, `ShimSnapshotGate`, in
`crates/ah-tui/src/record.rs`) are not yet bounded; they are tracked as
`issues/2026-11-23-recorder-per-command-sets-grow-for-the-whole-session.org`.
The memory guard bounds the process meanwhile.

The Claude task ledger (`ClaudeTaskLedger`, `crates/ah-agent-activity`),
which turns Claude Code's transcript into the session's activity signals,
remembers each tool call until its result is read, and of its input only
what the result's reading needs (`command`, `task_id`, `shell_id`). It kept
every call's whole input for the recorder's life, the content of every file
a `Write` or `Edit` wrote among them
(`issues/2026-12-10-the-claude-task-ledger-keeps-every-tool-calls-whole-input-for-the-recorders-life.org`).

The session watchers, which read the agents' session files and stores into
the recorder and the daemon, bound what one record can cost
([docs/guides/session-watcher-limits.md](../docs/guides/session-watcher-limits.md),
SEC-680/SEC-681). The bounds are those of
`JsonlFramingLimits::SESSION_WATCHERS` and
`store_value_bounds::MAX_RECORD_VALUE_BYTES` (`crates/ah-agents`); the Copilot
CLI watcher frames with the stricter `COPILOT_FRAMING_LIMITS`
(`session_watchers/copilot.rs`), whose record cap and reads are smaller:

| Bound                                                                            | Cap                            |
| -------------------------------------------------------------------------------- | ------------------------------ |
| one JSONL line, one file or document read whole                                  | 32 MiB                         |
| one read of a session file                                                       | 1 MiB                          |
| a file's history read at once (start from the end)                               | 256 MiB                        |
| one record's parse, by estimate, nested documents too                            | 256 MiB                        |
| one SQLite value read, and any value a watcher's or discovery's connection loads | 32 MiB                         |
| a Zed thread decompressed                                                        | 32 MiB                         |
| a Copilot Chat log's replayed state                                              | 256 MiB, by the parse estimate |
| a Cursor `workspace.json`                                                        | 64 KiB                         |
| the fields of one Cursor protobuf message                                        | about 2 million                |
| one Copilot CLI `events.jsonl` record (`COPILOT_RECORD_BUDGET`)                  | 16 MiB                         |
| one read of a Copilot CLI `events.jsonl`                                         | 64 KiB                         |

What they hold beyond one record is not yet bounded:

- ☐ an AntiGravity protobuf record's decode, which can take many times its
  length, and a Cursor conversation state's: the field cap does not count
  its maps' tables and allocations, and a sub-agent's state is decoded while
  its parent's is held
  (`issues/2026-12-12-an-antigravity-protobuf-record-decodes-into-far-more-memory-than-its-length.org`);
- ☐ the rows a session discovery or session list holds, each up to the value
  cap
  (`issues/2026-12-12-session-discovery-holds-every-rows-fields-up-to-the-value-cap.org`);
- ☐ a whole pass of records at once (OpenCode, Cursor IDE, Goose)
  (`issues/2026-12-12-the-opencode-watcher-holds-a-whole-pass-of-records-at-once.org`);
- ☐ per-session state that grows with the session
  (`issues/2026-12-11-session-watchers-keep-per-session-state-that-grows-with-the-session.org`);
- ☐ the session import's whole SQLite rows
  (`issues/2026-12-12-the-session-import-loads-whole-sqlite-rows-of-native-stores.org`).

The recorder's structures are shed through the guard's process-wide
shedders (`ah_memory_guard::add_shedder`, registered by the recorder once
it runs, since the guard starts before it): what it sheds so far is in
§ [Escalation of the recorder](#escalation-of-the-recorder-pmb-areq6), step 2.

The daemon growth reported from bare-002 was not reproduced on bare-004,
where daemons of two builds kept replacing each other every few minutes
(`issues/2026-11-23-daemons-of-two-builds-keep-replacing-each-other-on-one-host.org`)
and a fresh daemon stayed at 0.4–0.8 GB; the xps-nixos growth is the upload of
§ [The daemon's upload of a session's
recording](#the-daemons-upload-of-a-sessions-recording). The daemon's terminal
models (the agent-screen collector, recording replays) use the same bounded
parser, and its memory guard bounds it either way.

## The allocator's arenas

Serves: PMB-AREQ5.

<!-- cspell:ignore mallopt preparse -->

glibc's `malloc` gives each thread that allocates an arena of its own, up to
eight per core (`M_ARENA_MAX`,
<https://man7.org/linux/man-pages/man3/mallopt.3.html>). An arena keeps the
memory freed into it, so a process whose many threads each allocate and free
transient buffers holds the high-water mark of each thread. glibc applies
`M_ARENA_MAX` only to arenas created after the call. A thread that has
already taken an arena keeps it, so a limit set after the runtime's workers
start bounds nothing (FSA13 measured this for the daemon,
[Fleet-Session-Archive.md](Fleet-Session-Archive.md) §4 "Memory while
indexing").

**Which processes.** `ah`'s `main` parses the command line before it builds
the runtime (`ah_cli::preparse_command_line`), and then calls
`mallopt(M_ARENA_MAX, 2)` (`ah_rest_server::allocator::bound_malloc_arenas`)
for every command whose runtime is sized `Session` or `Host`
(`ah_cli::RuntimeSize`). Those are the long-lived commands: the agent
wrappers (`ah claude`, `ah codex`, …, the recorder and its `--no-record`
launcher), `ah agent record`, the TUI, and the daemon. A short command keeps
glibc's default, because it ends before the extra arenas can matter. The
standalone `ah-rest-server` binary sets the same limit first in its own
`main`.

**Not inherited.** `mallopt` changes only the calling process. `exec`
replaces the allocator's state, and `ah` does not set `MALLOC_ARENA_MAX` or
`GLIBC_TUNABLES`. The agent therefore runs with whatever allocator settings
the operator gave the wrapper.

**Effect.** The first case below was measured on nixos-ci-bare-002
(2026-12-03) with a debug `ah` built from `agents` at `19a0bd5460`, once
without the change and once with it. It ran a busy `ah claude` session for
120 s, with a stand-in agent writing lines of 80 B to
40 KB with cursor moves, about one every 2 ms:

| Process (threads)           | Arena heaps, before → after | `RssAnon` at 120 s, before → after |
| --------------------------- | --------------------------- | ---------------------------------- |
| recorder (`ah claude`, ~19) | 20 → 1                      | 85 → 75 MiB                        |
| `--no-record` launcher (~9) | 12 → 1                      | 50 → 49 MiB                        |

A 64 MiB heap is mostly reserved address space. It costs resident memory
only for the part an arena has used and not given back. So the saving grows
with the transient buffers each thread has held at its peak. It is the
pattern of the 62 heaps on bare-001, not a constant per heap.

The limit is not free in every allocation pattern. In a C program on the
same host, 56 threads each kept one block in 256 alive and freed the rest,
with blocks of 64 B to 256 KiB. That program ended at 250–290 MiB of
`RssAnon` with glibc's default, 500–515 MiB with two arenas and about
550 MiB with four, because the long-lived blocks of all threads share the
arenas and stop them from shrinking. With only transient blocks it ended at
7–18 MiB either way. The wrappers and the daemon, as measured above and in
FSA13, gain from the limit. A wrapper whose memory grows in a way the
limit does not help is still stopped by its memory guard (PMB-AREQ2).

## The memory guard

Serves: PMB-AREQ2, PMB-AREQ3.

The long-lived `ah` processes start a memory guard (`crates/ah-memory-guard`)
when they start, under a component name:

| Component        | Processes                                                                                                                                         |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-recorder` | a direct agent launcher that records (`ah claude`, `ah codex`, …), and `ah agent record`, which the daemon and `ah task` start for their sessions |
| `agent-launcher` | the `--no-record` launcher a recorder starts for the agent                                                                                        |
| `daemon`         | `ah daemon serve`                                                                                                                                 |

**What it measures.** The process's footprint: the memory the host cannot
reclaim without it, `RssAnon` + `RssShmem` + `VmSwap` of `/proc/self/status`
(`VmRSS` + `VmSwap` on kernels before 4.5). Mapped files are left out, since
the kernel can drop them under pressure; swap counts, because a process pushed
to swap still costs the host (on bare-004 most of the 45 GB was in swap). Only
Linux has the probe; elsewhere the guard does not start. A probe that fails is
reported once, and the process is unguarded until it succeeds again.

**The cap.** `AH_MEMORY_CAP_<COMPONENT>` (`AH_MEMORY_CAP_AGENT_RECORDER`,
`AH_MEMORY_CAP_AGENT_LAUNCHER`, `AH_MEMORY_CAP_DAEMON`) sets one component's
cap, `AH_MEMORY_CAP` every other's:

| Value                               | Cap                                                                                |
| ----------------------------------- | ---------------------------------------------------------------------------------- |
| unset                               | the smaller of 25 % of the available memory and 8 GiB (the daemon: at least 4 GiB) |
| `<n>`, `<n>KiB`, `<n>MiB`, `<n>GiB` | that many bytes                                                                    |
| `<p>%`                              | `p` % of the available memory                                                      |
| `off`                               | no guard                                                                           |

The available memory is the host's `MemTotal`, or the lowest `memory.max` of
the process's cgroup (v2) and its ancestors when that is lower, so that a
process in a memory-limited unit or container is stopped by its guard before
the cgroup's OOM killer. A value that does not parse is reported once and the
default applies. The wrappers and the daemon measured on bare-004 run at
0.1–0.8 GB, so the default leaves an order of magnitude of headroom.

The daemon's default is never below 4 GiB, and a growth limit stops it long
before its cap (§ [Growth](#growth)). A 2 GiB default (2026-11-24, after a
daemon on the 30 GB xps-nixos wedged it at 6.7 GB) was too low: a daemon that
has read one long recording whole holds about 2.6 GB from its first minutes
and stays there (nixos-ci-bare-001, 2026-11-25: a 913 MB recording, 165
wrappers, flat at 2.53–2.74 GB for 40 min), so it would have been stopped at
start-up and started again by the next `ah` command, in a loop. A daemon of a
host without such recordings stays under 0.8 GB.

The cap is per process: it stops one runaway process, which is the failure
seen in the field. It does not bound the sum of several guarded processes;
four processes at their caps can still fill a host. Nothing in the field has
needed more; a host-wide budget would be a design of its own.

**Cadence.** The guard checks every 10 s (`AH_MEMORY_CAP_INTERVAL_MS`
overrides it, for tests) on a thread of its own, so a stalled event loop does
not stop it. A check reads one small procfs file; at that rate it costs
microseconds per minute.

### Growth

Serves: PMB-AREQ2.

A cap high enough for a process's legitimate peaks stops a leak late, so the
daemon's guard also stops it on sustained growth below the cap
(`ah_memory_guard::GrowthLimit::for_component`):

- **Start-up.** No growth is judged in the first 15 minutes: the daemon reads
  its state and makes its first passes then.
- **Windows.** After it, the footprint is compared over consecutive 10-minute
  windows. A window that grew more than 1 GiB/h (about 170 MiB) counts.
- **Stop.** Two consecutive windows that count stop the process as the cap
  does (§ [Escalation](#escalation): shed, `SIGTERM`, a forced exit after the
  grace period), with the growth in the log line. One step that then stays
  flat, such as a client reading a long session once, does not.
- **Observed by.** The guard's tests run it over simulated hours: the
  bare-001 start-up (2.9 GB at 3 min, then flat) is never stopped, nor is one
  1.5 GB step; a steady 1 MB/s leak is stopped at 35 minutes, at about
  4.8 GB, and the bare-001 steps (+1.7 GB and +1.3 GB 13 minutes apart) after
  the second, both below the cap.

The wrappers have no growth limit: their footprint follows the agent's
transcript, which grows for as long as the session does.

### Escalation

1. _Soft limit_ (80 % of the cap): when the footprint crosses it, the guard
   sheds — it runs the shedders components registered with it and returns
   freed heap to the system (`malloc_trim`) — and logs a warning naming the
   footprint and the cap. It sheds and warns again only after the footprint
   has gone back below the soft limit. No component registers a shedder yet,
   so shedding is the allocator trim alone.
   _Amended (2026-12-05, issue
   `2026-12-04-the-recorders-memory-guard-ends-the-whole-agent-session-when-its-agent-builds`):_
   while the footprint stays above the soft limit, the guard also returns
   freed heap to the system at every check, not only when the limit is
   crossed. glibc keeps freed heap in its arenas, and one recorder on
   nixos-ci-bare-003 fell from 8.7 GB to 4.7 GB on its first trim, at its
   cap. The crossing is also told to the process's warning listeners
   (`ah_memory_guard::add_warning_listener`). The recorder records it in its
   session as a warning log event, so the operator sees it before any stop
   at the cap.
2. _Cap_: the guard sheds, measures again, and if the footprint is still at
   or above the cap it logs an error and asks the process to stop the way an
   operator would: it sends the process `SIGTERM`, but only once the process
   handles `SIGTERM` (while it does not — early in its start-up — the default
   action would kill it without its shutdown, so the guard says so and asks
   again at the next check). The recorder's `SIGTERM` path stops the recorded
   agent (`SIGTERM` first), finishes the recording and exits when the agent
   has (a foreground recorder with the agent's status, `ah agent record` with
   143); the daemon's runs its shutdown phases. Both are the paths a relaunch already
   recovers from: a stopped wrapper is relaunched with `--resume`, and the
   next `ah` that needs the daemon starts it.
3. _Last resort_: if the process is still running one grace period (60 s)
   after it was told to stop, whatever its footprint, or has been over the cap
   for a grace period without a stop that could be delivered, the guard exits
   it at once with status 75 (`EX_TEMPFAIL`): the host matters more than a
   shutdown that does not finish. Such an exit skips the shutdown: the
   recording loses what was still buffered in memory (it is written to disk
   as the session runs, so it holds everything before that), and a viewer's
   terminal is not restored. The agent's conversation transcript is the
   agent's own file, written as it goes, so it is not affected.

### Escalation of the recorder (PMB-AREQ6)

Serves: PMB-AREQ6. ◐ Step 2 partly implemented; step 1's notification
and steps 3–4 are not yet; until they are, the recorder follows
§ [Escalation](#escalation). For the recorder the steps above become:

1. _Soft limit (80 %): warn._ The guard trims at every check above it, and
   the crossing is a warning log event in the session (implemented). The
   agent is also told, once per crossing, through the class-1 kind
   `session.memory_pressure`: its recorder is near its cap, so it should
   avoid printing very large outputs to the terminal.
2. _Cap: shed recording work._ The recorder drops the live viewer's
   scrollback beyond the screen, the terminal model's scrollback (the
   recording on disk holds it), queued shim snapshot requests and the
   command-trace consumers' per-command state (snapshots of the commands in
   flight are skipped and logged). It trims and measures again; back under
   the cap, it continues fully and logs what it shed.
   _Implemented so far (2026-12-10):_ the guard's shed, on crossing the soft
   limit and at the cap, asks the recorder's loop to shed
   (`crates/ah-tui/src/record/memory_shed.rs`), which drops the frame
   scrollback but the last captured frame (`TerminalState::shed_frame_scrollback`;
   the lines keep their absolute numbers) and skips the queued command
   snapshots, and logs a WARN `recorder_memory_shed` with both counts. The
   parser's own scrollback is not shed yet: the `vt100` fork has no way to
   drop held lines in place, and rebuilding the parser would renumber them.
   The per-command sets are not shed yet either. The Claude task ledger,
   which held every tool call's input, is bounded instead
   (§ [Other structures](#other-structures)); whether it was what grew in the
   reported recorders was not measured.
3. _Still over the cap: restart in place._ The recorder `execve`s the same
   `ah` (same pid) as a runner that adopts the live session, through the
   hand-off of [Live-Upgrades.md](Live-Upgrades.md) § Stop and resume
   (`ah agent record --adopt`), except that the agent is not quit or retired
   and there is no resume command. The terminal's master descriptors, the
   session socket and the supervisor's pidfd cross the `execve` (they are not
   `O_CLOEXEC`) and the hand-off file names them. The new image appends to
   the recording as its next generation and continues the event numbering
   from the final manifest's `last_emitted_frame_seq`. The pid, the
   controlling terminal and the children are unchanged, so a terminal
   multiplexer sees nothing and the agent sees a short pause in its output.
4. _Last resort: detach, never stop._ If the restarted recorder reaches the
   cap again within its growth window, or the restart fails, the recorder
   finishes the recording with a `recorder_detached` marker, hands the
   terminal's master to the supervisor (`__ah-supervise-command-tree`, the
   agent's subreaper, which outlives it) over `SCM_RIGHTS`, and exits with
   status 75 (`EX_TEMPFAIL`). The supervisor relays the terminal, or holds it
   for `ah session attach`, and the agent runs on unrecorded. The forced exit
   (step 3 of § [Escalation](#escalation)) remains only for a recorder that
   cannot detach within the grace period, and it still never signals the
   agent's process tree.

**Transcript.** The agent's conversation transcript is the agent's own file,
written as it goes, so stopping the agent with `SIGTERM` leaves it complete;
the AH recording is finished by the normal stop path (PMB-AREQ3).

### Placement

Serves: PMB-AREQ4.

On Linux the daemon's spawner starts it as a transient user service
(`systemd-run --user`, `ah_server::spawn::spawn_in_user_unit`, the primitive
the hot upgrade's runner start already uses), so the user manager is its
parent and its cgroup is its unit's own. This is the parenting model
[Live-Upgrades.md](Live-Upgrades.md) § Who starts the runner already gives the
daemon on such a host; the runners a session needs are units of their own
there, so the daemon's limit never covers an agent's processes:

- **One unit per spawn.** The unit is named for the daemon's PID file and the
  spawn (`ah-daemon-<hash of the PID-file path>-<spawner pid>-<spawn number>`).
  A predecessor and its successor overlap during a hot upgrade, so the name
  cannot be one per daemon, and a daemon respawned after the first died
  during initialisation does not take over the first one's name, which the
  manager may still hold (both ran as one unit on bare-003, 2026-11-26). Which spawner starts the daemon is decided as
  before, by the per-PID-file spawn lock and the daemon's instance lock;
  systemd's unit names play no part in it.
- **The limit.** The spawner resolves the daemon's cap as the guard would for
  the daemon, from its own view of the host, and passes it to the daemon as
  `AH_MEMORY_CAP_DAEMON=<bytes>`, replacing what the operator set (a
  percentage would otherwise be taken of the unit's own limit). The unit
  gets `MemoryMax` of the cap plus a quarter, and `MemorySwapMax=0`. The
  explicit value matters: the guard's default is a share of the lowest
  `memory.max` on the process's cgroup path, and inside its own unit that is
  the unit's limit, so the daemon would otherwise set its own cap to a
  quarter of it. The quarter above the cap leaves the guard room to shed and
  exit first (§ [Escalation](#escalation)); the kernel is the backstop.
  `AH_MEMORY_CAP_DAEMON=off` starts the unit without a memory limit.
- **Fallback.** When `systemd-run --user` cannot start the unit (no user
  manager, no `systemd-run`, a non-systemd host), the spawn is the detached
  child of today, in the spawner's cgroup, and the spawner logs once why.
- **Choosing.** `AH_DAEMON_PLACEMENT` in the spawner's environment: `auto`
  (the default) tries the unit and falls back, `unit` fails the spawn when
  the unit cannot be started, `detached` never starts one. A spawner under
  the test harness (`NEXTEST` or `AH_TEST_HARNESS` set) that names none
  starts the daemon detached: in a unit of its own a test's daemon left the
  test run's cgroup, which the harness ends with the test, and outlived its
  test by hours (bare-003, 2026-11-26).
- **A death during initialisation.** No readiness pipe crosses
  `systemd-run`, so the spawner watches the unit's main process while it
  waits for the PID file and the control socket; a death is respawned like
  a detached daemon's, at most five times, and the last error names how the
  unit ended.
- **The successor.** The hot upgrade's successor
  (`spawn_activation_successor`) still starts in its coordinator's cgroup:
  ☐ it is to be placed the same way.
- **Readiness.** The readiness pipe a detached child inherits does not cross
  `systemd-run`, so a spawner that started a unit waits for the PID file and
  the control socket, as it already does when the pipe cannot be created.

## Implementation

- `crates/ah-memory-guard`: the cap, the probe, the escalation and the guard
  thread.
- `crates/ah-cli/src/main.rs` (after `preparse_command_line`) and
  `crates/ah-rest-server/src/allocator.rs`: the arena limit (PMB-AREQ5).
- `crates/ah-cli/src/memory_guard.rs` (started from `crates/ah-cli/src/main.rs`):
  which commands run a guard, under which component.
- `blocksense-network/vt100-rust` (branch `agent-harbor`), `src/parser.rs`:
  the OSC payload limit; pinned through `Cargo.lock`.
- `crates/ah-recorder/src/screen_snapshot.rs` (`FocusReporting`,
  `MAX_PARAMS`): the screen model's focus-reporting scan.
- `crates/ah-recorder/src/link_resolver.rs` (`TerminalLinkScanner`,
  `MAX_LINE_CHARS`): the terminal link scanner's line, its re-scans and the
  number of its emissions; `LINK_TARGET_BUDGET`, `LINK_LINE_BUDGET`,
  `LINK_ACTIVITY_BUDGET` and `resolve_token_bounded`: the size of its
  emissions.
- `crates/ah-core/src/scan_budget.rs`: the terminal output scanners' rule
  (`ScanBudget`, `BoundedBytes`, `BoundedItems`, `Truncation`) and the table
  of their caps; `crates/ah-core/src/local_task_manager.rs`
  (`PTY_LINE_BUDGET`): the PTY line extractor; `crates/ah-agents/src/copilot.rs`
  (`COPILOT_OUTPUT_BUDGET`): the Copilot output detector;
  `crates/ah-agents/src/session_watchers/copilot.rs` (`COPILOT_RECORD_BUDGET`,
  `CappedJsonlFraming`): the Copilot session watcher.
- `crates/ah-server/src/recording_tail.rs`, over
  `ah_recorder::AhrReader::block_at` and `read_block_records`: the
  incremental reading of a recording for upload.

## Key Integration Tests

- `vt100-rust/tests/osc_memory.rs`: 64 MiB of OSC payload, in every way an OSC
  can be opened, keeps the parser's heap within 4 × the limit + 1 MiB.
- `vt100-rust/tests/osc_limit.rs`: the drop policy, independence from read
  splits, recovery after an oversized OSC.
- `crates/ah-recorder/tests/terminal_state_memory_budget.rs`: the recorder's
  live terminal model stays within its allocation budget under an
  unterminated OSC.
- `crates/ah-recorder/tests/screen_model_focus_scan_memory_budget.rs`: a
  screen model fed `ESC [ ?` and 16 MiB of `;` keeps its heap within 1 MiB,
  then tracks the focus-reporting sequence after it and snapshots it.
- `crates/ah-recorder/src/screen_snapshot.rs` tests: the focus scan takes in
  at most 32 parameters of a 4 MiB parameter list and reads the sequences
  after it; it reads the parameters of a `CSI ?` sequence that `vt100`'s
  parser applies, and no others, read whole or a byte at a time.
- `crates/ah-recorder/tests/link_scanner_memory_budget.rs`: a terminal link
  scanner fed `ESC [ ?` and 16 MiB of `;` on one line keeps its heap within
  1 MiB, then finds the link on the next line at its line index and byte
  offset.
- `crates/ah-recorder/tests/link_resolver.rs`: after a 1 MiB or a 4000-character
  line, 10 000 `\r` or one-character rewrites keep the resolver's work within
  twice the characters fed; redraws that change nothing emit nothing; redraws
  that change a line re-emit its links.
- `crates/ah-recorder/tests/link_scan_emission_budget.rs`: a token with a
  million targets keeps the 32 best ranked, a line of 450 links its 64
  leftmost spans, spans too large together are cut at 64 KiB stored, and
  seeded random lines of nested escapes and paths nested 300 deep stay within
  the budgets, each with a truncation marker counting what was left out; a
  line within budget is emitted as before.
- `crates/ah-recorder/tests/link_scan_activity_memory_budget.rs`: 100 MiB of
  activity text with 2000 links keeps the resolver's heap within 16 MiB and
  its spans to the 1024 leftmost, with the marker counting the rest.
- `crates/ah-core/src/local_task_manager.rs` tests
  (`pty_line_extractor_bounds_*`, `pty_line_extractor_stays_bounded_*`): a
  100 MiB line keeps the extractor's line buffer within 16 KiB and is emitted
  cut and marked; a chunk of a million lines emits the latest 4096 after a
  marker; 16 MiB of seeded random output with nested escapes stays bounded;
  normal lines are emitted as before. `crates/ah-core/src/scan_budget.rs`
  tests: the helper's caps, policies and cuts.
- `crates/ah-agents/tests/copilot_output_bounds.rs`: a 100 MiB line is cut and
  marked, a million lines yield the latest 4096 events after a marker, a
  million nested brackets and seeded random output stay within budget, and a
  normal output yields the events it did before.
- `crates/ah-agents/tests/copilot_session_record_bounds.rs`: the Copilot
  session watcher reads past a 100 MiB record, from the log's start and from
  its end, within 48 MiB of heap; the record is left out and counted at its
  offset, a record nested 100,000 arrays deep is a parse failure, and the
  records after them still come. Seeded random logs fed in random slices are
  framed as the parser frames them, less exactly the records over the cap, and
  normal records come out unchanged.
- `crates/ah-server/tests/direct_upstream_memory.rs`: uploading a 64 MiB
  recording, and each later pass that sends a few new records, adds at most
  16 MiB to the daemon's heap.
- `crates/ah-server/src/recording_tail.rs` tests: a range read holds exactly
  the records the whole file holds there; a growing recording is read where it
  grew, a block still being written later; the lifecycle folded block by block
  is the whole file's; a replaced recording is read again.
- `crates/ah-memory-guard` tests: cap parsing, the footprint and cgroup
  probes, the escalation state machine, and a child process that keeps
  allocating is stopped through its `SIGTERM` handler near its cap, or exited
  after the grace when it ignores `SIGTERM`.
- `crates/ah-cli/tests/memory_cap_wrapper_exit.rs`: an `ah claude` recorder
  over its cap stops itself through its `SIGTERM` path, stops its agent with
  `SIGTERM`, keeps the agent's output to its last line in the recording, and
  exits cleanly.
- `crates/ah-cli/tests/wrapper_malloc_arenas.rs`: an `ah claude` wrapper, with
  a stand-in agent, has at most `SERVER_MALLOC_ARENAS - 1` glibc arena heaps
  (64 MiB-aligned anonymous reservations in `/proc/<pid>/maps`) in each of
  its multi-threaded `ah` processes once it has run for a few seconds, and
  the agent's environment has no `MALLOC_ARENA_MAX`.
