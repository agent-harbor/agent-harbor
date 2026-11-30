---
title: Session Lifecycle and the Session Abstraction
status: Implemented
last_updated: 2026-09-23
---

<!-- cspell:words ICRNL -->

# Session Lifecycle and the Session Abstraction

## Summary

Agent Harbor's core promise is that **a session keeps making progress** — the user starts a
task once and the system continues it across as many agent processes, restarts, and even
machines as needed.

This spec defines the **`Session`** abstraction: the durable identity of a unit of agent
work that is _aware of whether a live agent process currently backs it_, and that exposes a
single way to deliver a message and continue — whether by pushing to the live process or by
restoring the session and resuming. It is fully implemented and operational across `ah-core`,
`ah-rest-api-contract`, `ah-server`, `ah-agents`, and `ah-tui`. It powers the Manager Agent
replying to an agent's question ([`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making
and Autonomy) and migrating a session's leadership to another executor
([`Session-Leadership-Migration.md`](Session-Leadership-Migration.md)).

## Goals

- Define a `Session` abstraction layered above `RunningAgent` that owns the session's durable
  identity and history and knows whether a live agent backs it (`Live` / `Dormant` /
  `Resuming`).
- Define a single `deliver(message)` entry point that routes to the live process when one
  exists and otherwise restores the session and resumes it — unifying the two delivery paths
  that exist today.
- Define the canonical **session lifecycle transition events** (started, awaiting-input /
  became-dormant, resumed, ended) that other subsystems (analytics, the Manager, the UI)
  consume.
- Make "continue a session" a first-class operation that does not depend on the original
  agent process still being alive.

## Non-Goals

- The live-process handle itself — see [`RunningAgent.md`](RunningAgent.md).
- The per-agent resume mechanics (native session-file regeneration, `--resume`/`--session`
  flags) — those exist in `SessionForker` and the `AgentSessionWriter` impls and are reused,
  not redefined, here.
- Cross-executor migration — see [`Session-Leadership-Migration.md`](Session-Leadership-Migration.md).
- Analytics interpretation of the lifecycle events (idle/non-idle/turn) — see
  [`Session-Analytics.md`](Session-Analytics.md).

## Current Architecture (what exists today)

| Layer           | Type                                                          | What it abstracts                                                                                                   |
| --------------- | ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| Live process    | `RunningAgent` (`crates/ah-running-agent/src/lib.rs`)         | A running agent process (ACP / PTY / Remote). `is_running()` is a probe, not a state.                               |
| Launch/state    | `AgentExecutor` (`crates/ah-agents/src/traits.rs`)            | Spawning a binary; `export_session` / `import_session`.                                                             |
| Dormant history | `AgentSessionWriter` (`crates/ah-core/src/session_writer.rs`) | The agent's persisted conversation file; `inject_message` appends a user message for continuation.                  |
| Resume recipe   | `SessionForker` (`crates/ah-core/src/session_forker.rs`)      | Restores FS snapshot, regenerates the session file, injects a message, emits per-agent `--resume`/`--session` args. |

**Two unmerged delivery paths exist:**

- **Live push** — `POST /api/v1/sessions/{id}/prompt` → `TaskController::inject_message` →
  recorder socket (`InjectInput`). Best-effort: silently dropped if no live recorder is
  attached.
- **Dormant queue** — the `.ah/instructions.md` inbox written via the Context Files API and
  read by the dispatcher at the _start of the next iteration_.

Before the Session abstraction, the unified `POST /api/v1/sessions/{id}/input` route was a
stub that only logged, and `respond_to_feedback` only wrote the DB row for later polling. No
session-state type distinguished "live process exists" from "must be resumed." The contract
below closes that gap and is implemented by the current delivery boundary.

## The `Session` Abstraction

A `Session` wraps:

1. **Durable identity & history** — the session id plus its persisted state: the AHR recording
   and the agent's native session file (via `AgentSessionWriter`). This survives process death.
2. **An optional live handle** — `Option<RunningAgent>`. Present iff an agent process is
   currently backing the session.
3. **A liveness/restore state** (below).
4. **A resume recipe** — how to materialize a live handle from durable state, reusing
   `SessionForker` / `AgentExecutor::import_session` and the per-agent resume flags.
5. **A unified `deliver(message)`** — the single entry point that routes push-vs-resume.

### Session State

```
                 deliver() / start
   Dormant ───────────────────────────▶ Resuming ───────────▶ Live
      ▲                                                          │
      │  agent exits / process lost / explicit park              │
      └──────────────────────────────────────────────────────────┘
                          (history is always durable)
```

| State      | Meaning                                                                                                                                                                                                   |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Live`     | An agent process currently backs the session (`RunningAgent` present and running).                                                                                                                        |
| `Dormant`  | No live process. The session's history is persisted and complete; it can be resumed at any time. A session is `Dormant` after the agent exits, after it parks awaiting input, or after a controlled stop. |
| `Resuming` | A live process is being materialized from durable state (snapshot restore + session-file regeneration + agent launch). Transient.                                                                         |

`Live` vs `Dormant` is **authoritative state**, not a probe: the daemon records it, the REST
surface exposes it, and `deliver()` branches on it. (This replaces today's behavior where
`prompt_session` simply errors on a `Paused` session.)

### Unified Delivery

`Session::deliver(message)` is the single way any producer (a human via the WebUI/TUI, the
Manager Agent, a channel adapter) sends a message into a session:

- **If `Live`** -- append the message to the durable inbox, then push it to the running
  process. The committed input therefore survives server or launcher process death before
  consumption. There are two live transports, tried in this order:
  1. a **registered structured-prompt consumer**, which acknowledges a complete structured
     frame and turns the message into a new agent turn;
  2. failing that, the **PTY that wraps the session's TUI**, written as terminal input
     ended with Enter as a terminal sends it, a carriage return (`\r`). A TUI reads its
     terminal in raw mode, where a line feed is Ctrl+J and does not submit (Claude Code
     inserts a line break), and a line-reading program gets the `\r` as `\n` from the
     terminal (`ICRNL`).

  Canonical delivered history is projected only after the chosen transport succeeds.

- **If `Dormant`** -- append the message to the durable inbox and atomically transition to
  `Resuming`: restore the session (snapshot + session file), launch the agent with its resume
  flag, and have the resumed process consume the queued messages in order: every queued
  message but the last is a turn of the regenerated session file, and the last is the prompt
  the resumed process is launched with. A resumed agent never acts on a trailing user turn in
  its session (`codex exec resume`, `claude -p --resume`, `gemini --resume` and
  `opencode run --session` refuse to start without a prompt; the interactive TUIs open the
  session and wait), so the pending turn must be the launch prompt, and it is not also written
  to the file, where it would be taken twice.
- **If `Resuming`** -- append durably to that same ordered inbox; the already-running
  projection worker consumes it. `Provisioning` uses the same durable queue and its registered
  structured consumer drains it when the launcher becomes ready.

Failed or unavailable transport attempts are not durable user-history events. A delivery is
refused only when _no_ transport can carry it: no structured-prompt consumer, no terminal
connection, and -- for a session that is not running -- no successful resume. That refusal
names every cause; it is never a silent drop.

**The two live transports do not give the same guarantee, and the difference is deliberate.**
A structured-prompt consumer acknowledges the complete frame, so `delivered` means the agent
accepted a new turn. The PTY is byte-level and fire-and-forget: a successful write means the
bytes reached the terminal, and nothing reports whether the agent read them. `delivered` on
the terminal route therefore means _handed to the terminal_, and no stronger claim is made
anywhere in the product surface. A recorder or raw terminal connection is still not a
structured-prompt consumer, and it never acknowledges a structured frame on a consumer's
behalf; it is a second, weaker transport, not a substitute acknowledgement.

**A structured-prompt consumer that stops still answers for what it took.** When its
launcher ends (a headless turn that fails at once ends the session right after the
prompt that started it), the consumer stops reading new frames but first acknowledges
every frame it already read: `delivered` for one it dispatched to the agent, and an
ambiguous outcome for one it queued and never dispatched. It never closes the connection
on a frame it took without answering it, because the sender can then only report
`delivery_uncertain` for a prompt the agent in fact received.

This makes delivery **liveness-agnostic to the caller**. The caller does not need to know
whether an agent process is alive, or which kind of launcher started it; the `Session`
decides whether to push -- over the structured consumer or the terminal -- or to resume.
In particular, a one-turn `--non-interactive` launcher registers no structured consumer, and
a follow-up prompt or a feedback answer for such a session is delivered over its terminal
rather than refused.

Delivery is also **participant-aware**: `deliver` carries the sender as a
`Participant`, and the injection step renders the message to the agent with an
attribution header (or an untrusted-input envelope) rather than as an anonymous user
message. The `SessionResumed` deliverer field below is the coarse `kind` projection of
that participant. See [Multi-Participant Sessions](Multi-Participant-Sessions.md).

### Resume / Continuation and Account Affinity

Resuming a dormant session reuses existing machinery: `SessionForker` restores the filesystem
snapshot, regenerates the agent's native session file from the canonical AHR history, injects
the queued inbox messages but the last, and produces the per-agent launch (`claude --resume <id>`,
`codex resume <uuid>`, …) with the last queued message as its prompt. The relaunch runs in the
session's own output mode: a session first launched `--non-interactive` takes the pending turn
and exits, as its first launch did; a relaunch with no queued message (an explicit resume, a
switch-os materialization) has nothing to run non-interactively and opens the session
interactively, waiting for input. The resumed process is a new `RunningAgent` adopted by the same
`Session` (same session id, continuous history). Whether a turn is served by the original
process or a freshly resumed one is invisible above the `Session` boundary.

**The workspace a resume branches from.** A resumed session continues from its own workspace,
never from the repository it was made from. The snapshot provider is the one that made the
workspace when the session's recorded working-copy mode names it (`git_worktree` is the Git
provider's); otherwise it is detected from the workspace's path.

- On the Git and Btrfs providers the resume snapshots the dormant workspace with that provider
  and branches the resumed workspace from the snapshot: a Git worktree for Git, a copy-on-write
  clone for Btrfs. ZFS keeps its durable brancher.
- A workspace that no longer exists, or that the provider cannot snapshot, refuses the resume with
  the provider's reason. The session stays `Dormant` (a parked one stays due), and the server
  keeps serving. A resume never ends the server.

**The history a resume continues.** The regenerated session holds the conversation the history
recorded: the user turns, the agent's messages, and each tool call with its result, the two
folded into one call by their `tool_execution_id`, under the id the agent gave the call. A call
recorded twice (started, completed) is one call. A call with no recorded result is dangling and
handled as the agent's session writer declares. A result whose call the history lacks is left out.

**A lost execution's own transcript.** The history is a projection of the agent's transcript that
the recorder writes as the agent works. An execution lost mid-turn, its process killed with the
server under it, can leave a transcript holding turns the history never received, and in the
worst case the history holds none of them. So a relaunch names the workspace the lost execution
ran in (`ah <agent> --resume-recover-cwd <dir>`), and the launcher of an agent that can read its
transcript there resumes the more complete of that transcript and the seeded session.

- Only a transcript positively attributed to one of the session's executions is a candidate. The
  agent's home is shared: the AH-managed one by every session of the agent, and with
  `--home-isolation host` the user's own. The directory can therefore hold other sessions'
  transcripts and the user's own, and none of them is ever taken. Without an attribution nothing
  is recovered, even when the history is empty, and the relaunch is launched as before.
- Attributions are kept in `$AH_HOME/session-execution-transcripts.jsonl`, one line per
  attribution in the format of `recorded-native-sessions.jsonl`. Two writers add to it:
  - the launcher, for every Claude Code launch of an Agent Harbor session, without changing what
    Claude Code is given (`--session-id` stays the monitor bootstrap's alone,
    [Agent-Notification-Channel.md](Agent-Notification-Channel.md)):
    - a launch whose conversation is named before the agent starts is attributed at once:
      `<id>.jsonl` under the launch's project key, where `<id>` is the id the monitor bootstrap
      pins, the session the launch resumes in place, or the id a fork names;
    - a fresh launch lets Claude Code name its conversation, and its transcript is attributed when
      it appears, on positive evidence only. It must be:
      - new since before the agent started;
      - attributed by no one yet;
      - opened by a first user message recorded in the launch's working directory whose text ends
        with the launch's prompt. The launcher puts text only in front of a prompt, so a message
        that goes on past the prompt is another session's;
      - the only such transcript when it is seen.

      It is attributed at once. The launcher can be killed a moment after its agent starts (a
      server restart under a live session), and an attribution that waited would be lost with
      it. For a settle window of three seconds the launcher keeps watching: a second match in
      that time means the first was not proven, and the attribution is revoked
      (`$AH_HOME/session-execution-revocations.jsonl`). A revoked transcript is never a
      candidate again. A revocation newer than every attribution of the session leaves it with
      none, so nothing is recovered. Two candidates seen at once, or a launch without a prompt,
      attribute nothing. Each candidate's head is read once per change, and only up to its first
      user message.

      The evidence is not proof. Another conversation started in the same working directory
      whose first message ends with the same prompt, and which appears before this launch's own
      transcript, is attributed to this launch. It is revoked if this launch's own transcript
      appears within the settle window, and only if the launcher is still alive then. If this
      launch's transcript appears later, or the launcher is killed first, the attribution stands,
      and a relaunch can resume that conversation when the seed does not rule it out. The case
      needs the same directory, the same prompt and another session started within seconds
      before this launch's agent writes its first message;

    - a launch that continues a session it does not name (`--continue`, the resume picker) is not
      attributed;

  - the recorder, whenever its attribution follows a main session (`specs/AHR-Event-Fusion.md`
    § "Native Session Ownership Invariant", rule 3), forks included.

- For Claude Code, the candidate is the most recently attributed transcript of the session that
  lies under the lost workspace's project key in the configuration directory this launch uses,
  holds a conversation and is no larger than 256 MiB.
- The candidate wins only when it holds every user message, tool call and tool result the seed
  holds, and more than the seed. A recorded turn is never dropped: a seed holding a turn the
  transcript lacks, such as one delivered while the session was dormant, is kept. A seed message
  counts as held when it is contained in a transcript user message, so a first turn the launch
  composed around the recorded prompt (a prompt snapshot's task fragments) holds that prompt.
- A winning transcript is installed verbatim, except for its records' `cwd` and `sessionId`, as a
  new session with a fresh id under the relaunch's project key, and the relaunch resumes that id.
  The lost transcript is not changed. The relaunch is then a continuation: its prompt is the
  wake-up as given, and the snapshot's first turn is not composed around it. A relaunch that
  recovers nothing composes its first turn as any launch does.

**The relaunch runs as the first launch did.** It gets the same sandbox, tool allow-list,
Extensions, model and the task's LLM provider (endpoint and credential), through the same code
path.

- The session record stores the provider's endpoint, API style and model, never a configured
  credential.
- The credential is sealed in the device vault when the session is created, as a session
  credential that is never synced
  ([Credential-Threat-Model.md](Credential-Threat-Model.md) control 14).
- A relaunch after a server restart, which has no key in memory, opens it from the vault. A vault
  that does not unlock, or holds no entry for the session, refuses the relaunch with the reason.
  It never starts without the key or with another credential.
- The entry is removed when the session completes, fails (a launch refused before it started
  included), is cancelled or is deleted. A Dormant session (`stopped`, `paused`) keeps it, so
  resuming a session that already completed, after a restart, is refused for want of its key.
- The removal is made at the one point every status write passes, the server's session lifecycle
  journal: its observer forgets the entry on a terminal status or a removal, whichever path wrote it
  (a REST update, the status the session's recorder publishes, a deletion). At start-up the server
  also forgets the entry of every session that is gone or has ended (while it was down, or by
  another process).
- A session's end reaches its durable event log about a second before its row (measured 0.6 to
  1.1 s); the REST API reports the end from the event meanwhile. A daemon stopped in between
  leaves the row `running`. At the next start, before the remaining `running` rows are marked
  `stopped` (`Dormant`), a `running` row whose latest status event is `completed`, `failed` or
  `cancelled` takes that status, ended at that event's time
  (`ah_rest_server::startup_reconciliation`). So a session that finished is not made resumable,
  the API reports the same end before and after the restart, and the start-up pass above removes
  its entry. A session interrupted while it ran (its latest status event not terminal) is
  `Dormant` as before. `GET /api/v1/sessions/{id}` reports `terminalStatusPersisted`: `true` once
  the row holds the terminal status reported, so a client that keeps a record of the finished
  session takes it then, not at the first terminal status it reads.

**Preserving the session's `associated_account` across fork, crash restore, and resume** ✓
(Serves: [`RAR-AREQ6`](Credentials-Management.md#authoritative-requirements),
[`RAR-AREQ7`](Credentials-Management.md#authoritative-requirements);
Milestone: [`RAR4`](../milestones/2026-10-15-Repository-Account-Routing-and-Session-Affinity.milestones.org)):
Because LLM providers isolate prompt caches per account/organization
([Prompt Caching Across Providers and Agents](3rd-Party-Agents/Prompt-Caching.md)), every
`Session` durably records its bound `(agent_software, associated_account, associated_provider)`
on `SessionRecord` (`crates/ah-local-db/src/models.rs`) and in the `.ahr` stream
([Credentials Management → Session-to-Account Affinity and Persistence](Credentials-Management.md#session-to-account-affinity-and-persistence-)):

- **Crash recovery and `Dormant` → `Resuming` → `Live`**: When a session is restored after an
  agent or daemon crash, or woken from `Dormant` by `Session::deliver`, the resume recipe MUST
  re-bind the launched agent process and proxy session to the session's persisted
  `associated_account` (projecting that account's credentials into the AH-managed home and
  seeding `DynamicCredentialSource` with the session's effective repository LLM policy over
  $\text{GovernedRepos}(S)$). It never re-runs stateless `SelectionStrategy::Auto` from scratch on
  resume unless the persisted account is no longer permitted or permanently revoked.
- **Session forking (`SessionForker`, `crates/ah-core/src/session_forker.rs`)**: When a session
  is forked (process fork, in-place ephemeral fork for `--btw`, ACP `session/fork`, or
  `--seed-from`), the child `Session` inherits both the parent's cumulative
  `history_exposed_repositories` ($\text{GovernedRepos}(S_{\text{child}}) = \text{RemainingRepos}(S_{\text{child}}) \cup \text{GovernedRepos}(S_{\text{parent}})$)
  and the parent's current `associated_account` (verified against the child's effective
  repository policy) so the fork's first turn hits the parent's warm prompt cache without
  violating repository exposure boundaries.
- **Executor migration (`switch-os`)**: When leadership migrates to another executor
  ([`Session-Leadership-Migration.md`](Session-Leadership-Migration.md)), the target executor
  resumes the `Session` under the same `associated_account`.

_Implementation (`RAR4`):_ `ah_local_db::resume_session_account_affinity` (Dormant → Resuming,
re-binding the persisted account, falling back inside the persisted policy with
`SessionAccountSwitched(reason = "resume_account_unavailable")`) and
`mark_resumed_session_live` (Resuming → Live) run in `ah agent start` for every continuation it
launches; `SessionForker::{fork_session_with_affinity, fork_session_in_place_with_affinity}` and
`resolve_fork_account_affinity` carry the fork inheritance; see
[Credentials-Management.md → Durable Persistence and Lifecycle Preservation](Credentials-Management.md#durable-persistence-and-lifecycle-preservation-)
for the full list of wired entry points.

## Session Lifecycle Events

The `Session` emits canonical, timestamped transition events into the recorded session stream
(implemented as first-class variants synchronized across `ah-domain-types`,
`ah-rest-api-contract::types::SessionEvent`, `ah-acp-bridge`, and `.ahr` streams).
These are the source of truth other subsystems consume:

| Event                               | Emitted when                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ----------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SessionStarted`                    | The session's first live process starts (`SessionEvent::session_started`); ✓ records the initial `associated_account`, `associated_provider`, and effective repository LLM policy (`RAR4`).                                                                                                                                                                                                                                                                                                                                                                          |
| `SessionAwaitingInput`              | The session requests input and parks (goes `Dormant` waiting on a human/Manager reply). Carries the request that opened it (`SessionEvent::session_awaiting_input`).                                                                                                                                                                                                                                                                                                                                                                                                 |
| `SessionResumed`                    | A queued/delivered message causes the session to leave `Dormant` (carries the deliverer: human, Manager, system, or unknown; `SessionEvent::session_resumed`); ✓ reports the re-bound `associated_account` (`RAR4`).                                                                                                                                                                                                                                                                                                                                                 |
| `SessionWaitingForRateLimitReset` ✓ | The automated credential switcher holds an in-flight turn (`mode = "hold_in_flight"`) or parks the session `Dormant` until $t_{\text{reset}}$ (`mode = "park_dormant"`; `reset_at_ms` is the scheduled wake-up) to wait out a rate/usage limit (session or weekly) whose reset is within `wait-out-session-limit-up-to` (`N` minutes) or that no permitted alternate could serve; the `session.slow` timer pauses while it is active (the anti-halting stall publisher takes the same gate but has no production caller yet). Emitted by the LLM API proxy (`RAR5`). |
| `SessionRateLimitWaitCompleted` ✓   | The wait-out finishes (`outcome = "resumed_same_account" \| "cancelled" \| "switched_after_retry_failure"`), unpausing session watchdogs: emitted by the proxy after a held request is replayed (or switched away from), and on the resumption of a parked session — by `resume_session_account_affinity` on the continuation, or by the daemon's rate-limit wake-up worker (`RAR5`).                                                                                                                                                                                |
| `SessionAccountSwitched` ✓          | The automated credential switcher rotates the session to a policy-permitted alternate account (because the limit reset is more than `N` minutes away or the credential failed), or the operator moves it, updating the session's durable `associated_account` (`RAR4`, `RAR5`). Reasons: `rate_limit` and `auth_failure` (the proxy's runtime switcher, `RAR5`), `resume_account_unavailable` (the resume fallback), `executor_migration` (`switch-os --allow-account-switch`) (`RAR4`) and `operator` (`POST /api/v1/sessions/{id}/account-switch`).                |
| `SessionEnded`                      | The session terminates (completed / failed / cancelled; `SessionEvent::session_ended`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |

These events let the UI show live-vs-dormant accurately, let the analytics
[Session Activity Model](Session-Analytics.md#session-activity-model-idle-non-idle-turn)
reconstruct idle/non-idle/turn intervals precisely (rather than inferring them only from the
feedback table), and let the Manager know when a session is parked and resumable. The
`SessionResumed` deliverer field is what lets analytics distinguish a human-resolved wait from
a Manager-resolved one. A native terminal question that disappears without an
observed delivery uses `unknown`: it may have been answered directly in the terminal
or withdrawn. Unknown attribution must not claim a system or human delivery and
must not count as a Manager-prevented halt. Recorder question lifecycle events use
Unix milliseconds so question and resume events within one second retain their order.

## Relationship to Other Specs

- [`RunningAgent.md`](RunningAgent.md) — the live handle a `Session` optionally holds.
- [`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making and Autonomy — the Manager
  delivers a reply through `Session::deliver`, resuming the session if dormant; this is the
  `manager_reply` prevented-halting in [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md).
- [`Session-Leadership-Migration.md`](Session-Leadership-Migration.md) — `switch-os` relies on
  the `Session` surviving a change of backing executor.
- [`Session-Analytics.md`](Session-Analytics.md) — consumes the lifecycle events for the
  activity model.
- [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) — the loop driver's
  restart-from-persisted-state pattern is a `Session` continuation.
- [`Session-Events.md`](Session-Events.md) — the event stream the lifecycle events extend.
- [`Multi-Participant-Sessions.md`](Multi-Participant-Sessions.md) — the participant
  identity `deliver` carries and the attribution the injection step applies.
- [`Session-Sharing.md`](Session-Sharing.md) — invited co-drivers deliver through this
  path as attributed participants.
