# Process Memory Bounds

> **Status:** areqs PMB-AREQ1..3 stated by the operator on 2026-11-23
> (relayed from the operator-side managers with the AH-MEM-CAP brief);
> PMB-AREQ4 relayed on 2026-11-25 with the placement brief; PMB-AREQ5
> relayed on 2026-12-03 with the AH-WRAPPER-ARENAS brief. PMB-AREQ6
> approved by the operator on 2026-12-08 (relayed by agent-upgrades), with
> § [Escalation of the recorder](#escalation-of-the-recorder-pmb-areq6) ☐
> not implemented yet.
> Design: § [Bounded structures](#bounded-structures) ✓ terminal parser OSC
> limit, ☐ per-command sets, ☐ § [A session's history read for a
> request](#a-sessions-history-read-for-a-request) proposed on 2026-12-10
> (pin13, for agent-upgrades), not approved; § [The memory guard](#the-memory-guard) ✓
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
bounded; the per-command sets of § [Other structures](#other-structures) are
not yet.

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
because the growth was the unbounded command-trace queue, bounded in
`2e8567ec45` (0.6.22 on).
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

### A session's history read for a request

> **Proposed** 2026-12-10, not approved. Nothing below is implemented; the
> registration's part ([The daemon's upload of a session's
> recording](#the-daemons-upload-of-a-sessions-recording), "The session's
> description") is.

A server answers many requests about one session by decoding the session's
whole recording, `events.ahr`, into one `Vec<SessionEvent>`
(`load_session_events`, `crates/ah-rest-server/src/handlers/session_history.rs`).
Some need the history: the events view, `ah session logs`, the replay that
opens a session's event stream, a topic's catch-up, the LLM traffic view.
Most only check one fact in it:

- whether the stored session's row agrees with its recording (status, start,
  end, agent): `require_tenant_session`, caller `tenant_session_check`, ahead
  of almost every session route, `ah session show`, `files`, `diff` and the
  participant routes among them;
- the roster, who joined and who left: `sharing_join`, `sharing_drive`,
  `suggestion_delivery`, `participants`, `participant_remove`,
  `participant_downgrade` (the participant routes decode it twice, once in
  `require_tenant_session` and again for the roster);
- whether the session disabled filesystem snapshots (the last
  `session_metadata` `fs_snapshots` selector): `fs_snapshots`.

A decode holds the whole history at once, about twice the recording's size
(a 913 MB recording took about 2 GB per decode on bare-001, 2026-11-25). A
recording grows without limit while its session runs: on 2026-12-09 one
session on gpu-server-002 had recorded 6.06 GB, and each decode of it grew the
daemon by about 300 MB/min until the memory guard stopped the daemon at its
6 GB cap, every 13–25 minutes (`issues/2026-12-09-a-daemon-decodes-a-sessions-whole-recording-to-register-it-and-a-timed-out-decode-keeps-running.org`).
That path was the registration, which now reads no history; the others above
still decode the whole recording on every request, and one request for such a
session stops the daemon the same way.

**(1) A check reads the fold, never the history.** A single-user server keeps
each recording's fold as the recording is written (`recording_summaries`,
[Session-Activity-States.md](Session-Activity-States.md) § "Recording
summaries are kept as recordings are written"). The fold also keeps:

- the roster: each participant's last transition, as `SessionRoster` derives
  it from the events, so its size grows with the participants, not with the
  recording;
- the last `fs_snapshots` selector of a `session_metadata` event.

`FOLD_VERSION` rises, and the backfill folds every recording again. A check
reads the session's fold and folds what the recording appended since the
fold's position (`SessionEventsTail::resume`, at most the blocks written since
the last fold), so a check made just after a join sees the join.
`require_tenant_session` reconciles the row with that fold, as the
registration does now (`require_tenant_session_without_history`), and returns
no events; a route that needs the events asks for them. A session with no
fold yet is read as stored, as the list shows it.

A multi-user server (the hub) keeps no folds: there the events are rows of its
database, and the same facts are to be kept on write, beside the session's row.
Which store holds them there is left open by this proposal.

**(2) A whole-history read has a size limit.** A read that still needs the
whole history decodes at most `[server] history-load-max-bytes` of the
recording, 512 MiB by default (`0`: no limit). Of a longer recording it
decodes the last whole blocks that fit, found from the block index without
decoding the blocks before them, and its answer says so:

- a view that shows the history (the events view, `ah session logs`, the
  replay before the live stream, a topic's catch-up) shows that tail, marked
  as truncated, with the number of bytes left out and the time of the first
  event shown; the process logs one WARN `history_load_truncated` per session
  and caller, naming the session, the caller, the recording's size and the
  limit;
- a request whose answer a tail would get wrong (finding an event by its id
  or anchor before the tail, totals over the whole session such as the LLM
  traffic view's) fails with the problem `history-too-large`, naming the
  recording's size and the limit, instead of answering from part of it.

A read that holds one block at a time (the daemon's upload, an export written
as it is read) has no such limit: it holds nothing in proportion to the
recording.

**(3) Each caller's history reads are measured in bytes.** Beside
`ah_hub_history_loads_total{source,caller}` (reads) and
`ah_hub_history_load_events_total` (events), the server counts
`ah_hub_history_load_bytes_total{source,caller}`, the recording bytes each
caller's reads decoded, and `ah_hub_history_load_truncated_total{caller}`.
A read of more than 64 MiB also logs one INFO `history_load_large` with the
caller, the session, the bytes and the time it took, so a daemon whose
metrics nobody scrapes still shows which caller read what.

**What a viewer of a 6 GB session sees.** Today the request does not answer:
the daemon decodes the recording until its memory guard stops it (about
20 minutes for 6 GB), the request fails when the daemon goes, and every other
session that daemon serves goes offline with it. Under this proposal:

- the session list, the session's page and `ah session show`: unchanged and
  complete (status, agent, model, prompt, start, end, wait state), from the
  session's row and its fold;
- the participants: the whole roster, from the fold;
- the events view and `ah session logs`: the last 512 MiB of the recording,
  about the last twelfth of a 6 GB one, under a notice that the session's
  recording is 6.1 GB and earlier events are not shown; the live events after
  it stream as before;
- a link to an event before that tail, and the LLM traffic view: a
  `history-too-large` error naming the 6.1 GB recording and the 512 MiB limit;
- the daemon: at most one tail's decode per request (about 1 GB of memory at
  the default limit), released when the request ends or is abandoned.

### Other structures

The live terminal model keeps at most `LIVE_SCROLLBACK_LINES` (10 000) lines
of scrollback ([ah-agent-record.md](ah-agent-record.md) § 7.2). Structures that
grow per recorded command with a small constant per entry
(`AgentCommandTracker::seen_starts`, `ShimSnapshotGate`, in
`crates/ah-tui/src/record.rs`) are not yet bounded; they are tracked as
`issues/2026-11-23-recorder-per-command-sets-grow-for-the-whole-session.org`.
The memory guard bounds the process meanwhile.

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

Serves: PMB-AREQ6. ☐ Not implemented yet; until it is, the recorder follows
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
