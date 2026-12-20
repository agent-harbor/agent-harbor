# Session Activity States

> **Status:** ☐ Proposed, 2026-11-05 (operator request R15). Serves
> [NI-AREQ1 and NI-AREQ2](WebUI-PRD.md#needs-input-authoritative-requirements)
> and the safe checkpoint of
> [LU-AREQ8](Live-Upgrades.md#lu-areq8-a-safe-checkpoint-is-the-end-of-a-turn).
> Open decisions: [NI-OD1 to NI-OD6](#open-decisions) (NI-OD5 and NI-OD6 decided by
> the operator, 2026-11-10; NI-OD3 and NI-OD4, 2026-12-11). Plan:
> [`milestones/2026-11-05-Needs-Input-Classifier.milestones.org`](../milestones/2026-11-05-Needs-Input-Classifier.milestones.org).

## Overview

Agent Harbor tells the operator which sessions need them: the "Needs your
input" card state, the Input-Required inbox and its Prev / Next buttons
([Inbox-Prioritization.md](Inbox-Prioritization.md)), `ah session list`, the
notification channel and the Manager's decisions all read one fact,
`awaiting_input`. Until this document, that fact was set by the agent's
turn-end signal alone. Claude Code's `Stop` hook fires at **every** end of
the main agent's turn, also while background sub-agents ("Waiting for N
background agents to finish"), background shells or Monitors run, whose
completion resumes the agent without the operator. Such a session was
listed as needing input although it was working.

Live Upgrades has the same question in another form: its safe checkpoint
is a turn end "with no sub-agents running and no pending tool executions"
(LU-AREQ8), computed from the activity record of
[Live-Upgrades.md § The activity model](Live-Upgrades.md#the-activity-model).

This document defines the **session activity state** that both read, the
signals that feed it for each agent, how it travels from the recorder to the
REST server (the hub) and the inbox, and the scenario files that prove it.

## States

A session is in exactly one state at a time. The first row that holds wins:
a wait for the operator, an open question (a) or a turn end (b), ranks
above `stopped`, `interrupted` and `ended`
([§ A stop or a lost execution does not end a session](#a-stop-or-a-lost-execution-does-not-end-a-session),
operator decision, 2026-11-10).

| State                   | Holds when                                                                                                                                                                                                                                                                                                                                                                                                     | Needs input |
| ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- |
| `waiting_on_operator`   | (a) a question, permission prompt, menu or login request is open, or the agent's login has expired ([§ An expired login](#an-expired-login)), **whatever else runs**, and also after the agent process has exited ([§ A question outlives its agent](#a-question-outlives-its-agent)); or (b) the turn has ended and the record holds no self-resuming work, also after the session was stopped or interrupted | **yes**     |
| `stopped`               | an operator, a manager or policy stopped the session deliberately (status `stopped`); it is resumed on request                                                                                                                                                                                                                                                                                                 | no          |
| `interrupted`           | the session's execution was lost without anyone deciding to stop it: its host crashed, restarted or went away, its recorder vanished, or its agent process crashed (status `interrupted`); it is expected to resume                                                                                                                                                                                            | no          |
| `ended`                 | the session's work has ended: a final status other than `stopped` and `interrupted` (`completed`, `failed`, `cancelled`, `finished`, `reclaimed`), which the REST server keeps beside the state                                                                                                                                                                                                                | no          |
| `waiting_on_background` | the turn has ended and self-resuming work runs: sub-agents, tool executions, background commands, watchers, pending schedules                                                                                                                                                                                                                                                                                  | no          |
| `working`               | a turn is running                                                                                                                                                                                                                                                                                                                                                                                              | no          |
| `idle`                  | the agent sits at its prompt and no turn has run since it started: a session launched without a task, or not yet given one                                                                                                                                                                                                                                                                                     | no          |

The recorder publishes `ended` when the agent process exits (rule T6). That
is a fact about one execution, not about the session: the REST server reads
the session's state from the final status that follows it, so an agent exit
read alone shows `ended` only until that status arrives, and a session whose
status is `stopped` or `interrupted` is not `ended`.

**Self-resuming work** is work whose completion, event or deadline starts a
new turn of the agent by itself. It is read from the activity record:

```text
self_resuming = sub_agents ∪ tool_executions ∪ background ∪ watchers ∪ schedules_pending ∪ queued_input
needs_input   ⇔ state = waiting_on_operator
checkpoint    ⇔ turn = ended ∧ sub_agents = ∅ ∧ tool_executions = ∅ ∧ ui = idle prompt   (LU-AREQ8)
```

The two predicates read the **same record**, kept by the same tracker in the
runner; they differ only in which classes they count, and how they read a
class no signal observes:

| Class                             | Blocks `needs_input`                      | Blocks `checkpoint`                    |
| --------------------------------- | ----------------------------------------- | -------------------------------------- |
| `sub_agents`, `tool_executions`   | yes                                       | yes                                    |
| `background`                      | yes                                       | no (captured and re-armed, LU-AREQ9)   |
| `watchers`                        | yes ([NI-OD1](#ni-od1-monitors))¹         | no (LU-AREQ8)                          |
| `schedules` (pending)             | yes ([NI-OD2](#ni-od2-scheduled-wakeups)) | no                                     |
| `queued_input` (T9)               | yes                                       | no                                     |
| a class this agent cannot observe | **no**: read as empty                     | **yes**: read as not empty (OD-19 (c)) |

¹ Except the notifications Monitor that Agent Harbor's proxy synthesised for
the session ([NI-OD1](#ni-od1-monitors)).

The asymmetry on unobservable classes is deliberate. A wrong `checkpoint`
restarts an agent mid-work, so it errs toward waiting. A wrong
`waiting_on_background` hides a session from the operator for as long as it
lasts, so `needs_input` errs toward showing it: for an agent that reports no
sub-agents (Codex today), "needs input" stays what its turn-end signal says.
The state still carries which classes were unobservable, so a surface can
say "may still be working".

### A question outlives its agent

> **Operator decision, 2026-11-10.** A session that stopped on an open
> question shows as waiting. Before it, this table ranked `ended` first, so
> the session view read such a session as `ended` (`awaiting_input: false`)
> while the inbox kept its question as an item
> ([Inbox-Prioritization.md § How the server serves it](Inbox-Prioritization.md#how-the-server-serves-it),
> [Agent-Question-Automation.md § Human Fallback](Agent-Question-Automation.md#human-fallback-inline-card--inbox-on-stop)).

A wait of kind (a), an open question, permission prompt, menu, dialog or
login request, holds until it is **answered** or **dismissed**, whether or not the agent
process still runs. The session reads `waiting_on_operator`
(`awaiting_input: true`, `state_source: native-question`, unless the
recorder's own `waiting_on_operator` names another source) through:

- the agent's exit: the recorder publishes `waiting_on_operator`, not
  `ended`, when a question is open as the agent exits, and a published
  `ended` (a recorder that predates this decision) does not end the wait;
- the final statuses that only say the process ended: `stopped`,
  `completed`, `failed` and `finished`. None of them answers the question,
  and answering a stopped session restores it
  ([Agent-Question-Automation.md § Human Fallback](Agent-Question-Automation.md#human-fallback-inline-card--inbox-on-stop)).

It is **answered** by a resume (`SessionResumed`, the delivery of an
answer), or by a published state other than `waiting_on_operator` and
`ended` (the restored agent working, idle or waiting on background work),
and, for a session whose recorder publishes no state, by user input or a
tool call (§ Where the state is computed and how it travels). It is
**dismissed** by a status that ends the session for good: `cancelled`, or
`reclaimed` (the session's resources are released, so no answer can be
delivered). No other dismissal exists, by operator decision NI-OD6: the inbox has
no dismiss action and no age limit, and a session that nobody will resume
leaves it when the operator deletes it
([§ Abandoning a session is deleting it](#abandoning-a-session-is-deleting-it)).

A wait of kind (b), a turn end, outlives a deliberate stop and a lost
execution (`stopped`, `interrupted`) but not the end of the session's work:
a final status other than those two ends it, as it does in the inbox
([§ A stop or a lost execution does not end a session](#a-stop-or-a-lost-execution-does-not-end-a-session)).
A published `ended` alone ends neither kind of wait: the final status that
follows it decides.

On a single-user server (a workstation's daemon or a hub), the session view
(the REST session list and detail, `ah session list` / `show`) and the inbox
copy this rule's result from the session's one persisted wait-state row, the
fold over its timeline (`WaitFold`;
[§ The wait state is kept per session](#the-wait-state-is-kept-per-session)),
so a session stopped on a question is waiting in all of them or in none,
whatever its recorder publishes. A multi-tenant server keeps no such rows,
and its session list carries none of these fields (same section). A question on a session that will not be resumed stays an inbox
item until the session is deleted
([NI-OD6](#ni-od6-dismissing-a-question-whose-session-will-not-be-resumed)).

### Native questions need positive proof

#### SAS-AREQ-R94: a native question is a picker the agent drew, and a later turn end retires it [status:approved]

_Approved 2026-12-18 by the operator (Ledger R94): native questions are the
inbox's highest layer, so a false one must never be raised._

A question an agent draws in its own terminal (the recorder's native-TUI park,
request `<session>:native-question:<n>`) is raised only on **positive proof** that
an interactive prompt is on screen:

- The agent's tool call (`AskUserQuestion`, `request_user_input`,
  `ask_question`, `ask_user`) seen by the LLM proxy is authoritative for the
  question's content; the screen confirms that it is drawn.
- Read from the screen alone, a Claude Code picker counts only with its own
  frame: its key footer (`Enter to select`, `Esc to cancel`, …) under its
  options or its top rule above them, and no live composer (a `❯` row under a
  rule) below them, since a picker replaces the composer. A prompt that is a
  transcript row (a turn's footer `✻ Worked for 4s · done`, a `⎿` notice such
  as a usage limit, a `⏺` message such as unfinished background tasks) is never
  a question. A message submitted into an idle session, echoed as `❯ <text>` with
  its wrapped rows indented under it, is therefore not a cursor and options.

A native question's wait ends:

- when it leaves the screen without an answer (the recorder publishes a
  resume by an unknown deliverer);
- when a later turn end is recorded (an agent never ends its turn while its own
  picker waits): the wait becomes that turn end;
- as any question's does (§ A question outlives its agent).

The fold also undoes a native park whose question is a transcript row, which a
recorder before this rule could raise: the session keeps the wait it had before
the park (fold version 4 refolds the kept rows). A question parked by an agent
that has exited outlives it as before, and the inbox marks only a running
agent's question as blocking live
([Inbox-Prioritization.md § Live blocking questions](Inbox-Prioritization.md#live-blocking-questions)).

### An expired login

> _Approved 2026-12-10 by ZK (login_expired)._ Relayed by fm-mgr. Serves
> [NI-AREQ3](WebUI-PRD.md#needs-input-authoritative-requirements).

When a turn ends because the provider no longer accepts the agent's login, the
session waits on the operator with the wait reason `login_expired`. This is a
wait of kind (a): it holds whatever else runs and outlives the agent process,
as an open question does ([§ A question outlives its agent](#a-question-outlives-its-agent)),
because no work the agent resumes by itself can succeed without a login.

**What the detector reads.** The runner sets `login_expired` at the turn end
when either of the following signals was seen in that turn:

- **The agent's own expired-login message.** For Claude Code this is a main-transcript
  `assistant` line with `model: "<synthetic>"`, `isApiErrorMessage: true` and
  `error: "authentication_failed"`, an API-error turn end (§ Turn starts).
  The detector keys on the `error` field, not on the wording, because the
  wording changes between releases. Measured examples:
  - Claude Code 2.1.322 writes "Login reached its time limit · Please run
    /login" (four home-pc sessions, 2026-12-08).
  - Claude Code 2.1.198 writes "Not logged in · Please run /login".
  - The provider's `401` body behind both reads `authentication_error`,
    "OAuth token has expired."
    ([Credential-Switching.md](3rd-Party-Agents/Credential-Switching.md), Q2).

  Each other agent's expired-login message is recognised from captures, one
  recognizer per agent, beside its other turn-end signals
  ([§ Other agents](#other-agents)). An agent with no recognised message uses
  the proxy's signal alone.

- **The `401` the LLM proxy passed to the agent.** The proxy, remote or local,
  records a provider `401` that it passes on to the agent for the session's
  request ([Remote-LLM-Proxy-Account-Selection.md § What each state does](Remote-LLM-Proxy-Account-Selection.md#what-each-state-does)).
  A `401` the proxy detoured to an alternate account and answered with a
  success does not count. Neither do the proxy's own `401`/`407` answers, nor
  the `401` the switch coordinator sends to make the agent re-read its
  login (M1′), because the agent's next request succeeds
  ([§ What counts as a `401`](Remote-LLM-Proxy-Account-Selection.md#what-counts-as-a-401)).
  The proxy's `403` organization refusal is not an expired login; it keeps
  its own handling ([§ The organization refusal](Remote-LLM-Proxy-Account-Selection.md#the-organization-refusal)).

A turn that ends on any other API error (a rate limit, a lost connection, a
refused proxy tunnel) is an ended turn, as before.

**How it travels.** The recorder parks with the `SessionAwaitingInputKind`
refinement `login_expired`, which is appended to `AwaitingInputKind` under
rule 3 of
[Session-Events.md § Wire compatibility of the SSZ union](Session-Events.md#wire-compatibility-of-the-ssz-union).
A peer that predates it reads the wait as a park of unknown kind, so the
session still needs input. The recorder also publishes `session.activity.state`
with `reason: "login_expired"`, and when it knows the session's account
(`<agent>:<name>`, as the proxy keys it), it adds `account`. The session view
and the inbox read it as `state_reason` (§ Where the state is computed and how
it travels).

_Approved 2026-12-10 by ZK (login_expired rotation)._ Relayed by fm-mgr.

**Credential rotation.** The item is not answered with text. The inbox hands
it to credential rotation, which tries these remedies in order:

1. **Switch the account.** If a remote proxy of the organization serves the
   session, its policy permits another account and the session is not named
   to one account, the session is switched to that account. Rotation asks for
   the switch that the operator's `POST /api/v1/sessions/{id}/account-switch`
   performs, with the `balanced` strategy, and the switch is recorded as
   `SessionAccountSwitched` with the reason `auth_failure`.
2. **Renew the login.** Otherwise (no remote proxy serves the session, as
   for the agent's own login behind the host's local proxy, or the switch is
   refused: `no_alternate`, `pinned`, …), rotation renews the login itself
   by raising a login request bound to the session
   ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)), for the
   agent's login provider (`claude`, `chatgpt`, `gemini`, …), without waiting
   for anyone to ask for it (operator decision, 2026-12-10). The request is
   the interactive part: a person completes the sign-in in its login
   surface. The server runs nothing interactive itself.

Once the session has a working login (the switch is done, or the login
request is completed), rotation resumes it automatically with a
continuation prompt, so the interrupted turn runs again. A completed
rotation login request delivers that prompt in place of the generic
login-completed message. No one confirms
the resume (operator decision, 2026-12-10). The prompt is delivered as any
prompt is (a direct session's through its origin), at most once per wait,
and rotation then records `SessionResumed` (deliverer `system`), which
releases the wait whatever the recorder publishes.

Rotation runs on the server that holds the session's inbox item, once for
each wait. It runs whoever manages the session, and the Manager's scheduler
leaves `login_expired` items to it. The item carries what rotation did as
its `rotation` block: `outcome` (`rotating`; `login_requested`, with the
`loginRequestId`, once it raised the login request; `needs_operator` when it
could neither switch nor raise one), the `reason` (the switch's refusal code,
such as `holder_unreachable` or `no_alternate`) and the operator's `actions`
([REST-Service/API.md](REST-Service/API.md), the inbox item). A switched
and resumed session leaves the inbox.

A Manager may run the whole rotation on a session it manages: the switch to a
permitted alternate account, and the login request, which reaches the
operator as any login request does (operator decision, 2026-12-10).

Besides completing the login request, the item offers `send_login`: it sends
`/login` to the session, after which the agent's sign-in is an
[AQA-AREQ4](Agent-Question-Automation.md#aqa-areq4) prompt of kind `login`.

**Release.** The wait is released as a question's is: by a resume, by a
published state other than `waiting_on_operator` and `ended`, or by
`cancelled` or `reclaimed`.

### A stop or a lost execution does not end a session

> **Operator decision, 2026-11-10 (NI-OD5).** `stopped` is no longer
> overloaded. A host that crashed or went offline does not end a session:
> per [Agent-Session-Supervision.md](Agent-Session-Supervision.md#ss-2-remain-open-until-proven-terminal),
> such a session is expected to resume when its host is back, or on another
> machine if it stays away. Before this decision every one of the causes
> below wrote `stopped`, the session view read a stopped turn end as `ended`
> and the inbox kept it as an item.

The session status (`sessions.status`, `SessionStatus`) tells two causes
apart that it used to write as one `stopped`:

| Status        | Written when                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Writer                                                                                                                                                                                                                  |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `stopped`     | someone decided the session stops: `ah session stop` and `POST /api/v1/sessions/{id}/stop`, a task's stop applied to its sessions, a stop that withdraws a launch before its agent starts, a launch process that receives `SIGINT` or `SIGQUIT`, and the recorder when the agent exits because the recorder itself stopped it on request (the task manager's stop, a `SIGINT` to a headless recorder)                                                                                                                                                                                                                                                   | the store's stop (`TaskExecutor::stop_task`, `stop_session`, the task lifecycle fan-out, the launch fence), the launch's settlement (`RunSessions::stop_run`), the recorder                                             |
| `interrupted` | the execution was lost and nobody decided it: a daemon that starts and finds rows a previous daemon, a crashed process or a rebooted host left `running`; a recorder that disconnected without a final status; a recorder no one restarted within the adoption grace period; an agent process killed by a signal the recorder did not send (the OOM killer's `SIGKILL`, a `SIGSEGV`), and likewise an agent a launch runs without a recorder; an agent that exits with a non-zero code no stop explains (a crash, 2026-11-12); a launch process or recorder that loses its terminal (`SIGHUP`) or receives a `SIGTERM` (a reboot or logout, 2026-11-12) | the daemon's startup reconciliation (`mark_running_sessions_interrupted`, `mark_stale_recording_interrupted`), the daemon's recorder-disconnect marker, the recorder (its exit-status mapping), the launch's settlement |

The recorder tells the two apart by who ended its agent. The agent exits
because the recorder stopped it on request when the task manager asked it to
(`ah session stop`, which reaches the recorder as a stop over its task-manager
connection, never as a signal to the recorder's process) or, for a headless
recorder, when it received `SIGINT`: `stopped`. It is `interrupted` when the
recorder ended it because the recorder received `SIGTERM` (a reboot or a
logout: [§ How an execution ends](#how-an-execution-ends-operator-decisions-2026-11-12),
decision 1), lost its terminal (`SIGHUP`) or the process that launched it,
when the agent died by a signal the recorder did not send, and when the agent
exited with a non-zero code without a signal and without a stop
(decision 2). An agent that exits on its own with code `0` remains
`completed`. A launch that runs its agent without a recorder reads its
agent's end by the same rule: a death by a signal the launch did not send,
and a non-zero exit no stop explains, are `interrupted`, not `failed`.

**A later settlement keeps a dormant status.** One execution's row is
settled by more than one writer, in turn, and the later one must not write
an outcome over the recorder's `stopped` or `interrupted`, because that
outcome would end the session and release its turn end's wait:

- A launch that runs its recorder in process settles the row after the
  recorder returns. It reads the status the recorder emitted for this
  execution (the recorder hands it back, `RecordArgs::terminal_status`,
  in the foreground launch's own settlement or, inside a detached child,
  the child's), not the row, and writes a `stopped` or `interrupted` from
  there instead of its outcome, even while the row still reads `running`
  because the daemon has not applied the recorder's status yet. From the
  row itself it keeps only an operator's stop in progress or done: a
  `stopped` or `cancelled`, which no settlement overwrites, whatever the
  recorder emitted, and a `stopping`, which it writes `stopped`
  ([§ How an execution ends](#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 1). An `interrupted` the row holds without
  this execution's recorder having emitted it (a daemon's startup mark,
  possibly from before this execution) is not kept: the launch's outcome
  replaces it.
- A daemon that starts and finds a row left `running` settles it from its
  event log before it marks the remaining `running` rows `interrupted`. It
  accepts only the latest status event (by its own timestamp, the append
  order breaking a tie), only when that is `completed`, `failed`,
  `cancelled`, `stopped` or `interrupted`, and only when it is newer than
  the session's latest start or revival in the log: a status that is not
  terminal (`running`, `resuming`, ...), a `session_resumed` event, or a
  local resume's attempt marker. The row takes that status, ended at that
  event's time, so a deliberate stop is not relabelled. A status older
  than the latest start ended an earlier execution, and the row is left
  to the marking. Every resume path records a start before the row is
  `running` again: the reservation appends `resuming`, a delivery its
  `session_resumed`, a local fork its attempt marker, and activation
  appends `running`.
- The recorder-disconnect marker appends nothing for a session whose row
  holds an operator's `stopped` or `cancelled`, or the `stopping` of one
  in progress: a status event later than a terminal row's end decides the
  session view, so a marker would relabel the stop. The marker's only
  status is `interrupted`, whether the recorder's connection closed
  cleanly or failed with a read error. When neither the session's recorded
  recorder process nor its runner still lives (the wrapper was killed: the
  OOM killer, a `kill -9`), the marker also ends the session's row
  `interrupted`, with its end, as the daemon's startup reconciliation does,
  so the name the session held is free for the next launch
  (`specs/Session-Handles.md` SH-AREQ5). A recorder that still runs may
  reconnect after the marker's grace and is not revived from it, so its row
  is kept `running`.
- The session view does not let a recorded `interrupted` later than the
  end of a row that holds `stopped` or `cancelled` decide the session's
  status. A daemon's stop of a launch it signals writes the row before the
  recorder exits, and the recorder reads that `SIGTERM` as a lost
  execution ([§ How an execution ends](#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 1), so its `interrupted` lands after the row's stop. Nor does it
  let one decide over a row that holds `failed`: a launch that observed its
  own failure settles the row `failed` and exits non-zero, and the recorder
  that wraps it reads that exit as a crash (decision 2). A later status of
  any other kind still decides, as before.
- A session whose recorder process still runs reads `running` even when
  its row or recording says it ended, because a row can be stale while its
  recorder records on. The recorder is known by either of two facts: the
  process the daemon attested when it registered the session's control link
  (its record in the session's recording directory and the live-recorder
  index beside the recordings, with the process's start time where the
  system reports it, so a reused pid is not taken for it), or a command line
  `ah agent record --session-id <id>`. The first is what names an
  `ah <agent>` launch's recorder, which records in-process and whose command
  line names no session (issue
  `2026-12-08-the-session-view-never-sees-an-ah-lite-recorder-as-live-because-it-matches-only-agent-record-session-id-command-lines`).
  That does not apply to a `failed` session, nor to an `interrupted` one whose recording
  holds its agent's exit since its latest start (the `[exit] status=N` or
  `[pty:exit] code=N` the daemon logs for the exit its recorder reported, or
  a published `ended` state): that recorder reported its own agent's end and
  is only tearing down, and reading `running` would hide the crash and its
  resumable turn end. An `interrupted` with no recorded exit (a daemon's
  startup mark, the recorder-disconnect marker) is still read `running`
  while the recorder lives, since that recorder may reconnect.

Both are **dormant** statuses: the execution has ended and the session has
not. Neither is an outcome. Both stay resumable as `stopped` always was
(`SessionStatus::liveness` is `Dormant`, `DORMANT_SESSION_STATUSES`), and an
`interrupted` session is the one the supervisor's recovery rules
([Agent-Session-Supervision.md § 5](Agent-Session-Supervision.md#5-recovery-classification-and-continuation-input):
crash, OOM, vanished process, host reboot) restore and resume; a `stopped`
one waits for the operator to resume it. Until those rules run for a
session (Agent-Session-Supervision.md's milestones), an `interrupted`
session is resumed as a `stopped` one is, by a delivery or `ah session
resume`, and the daemon's adoption of a recorder that comes back revives
an `interrupted` row exactly as it revived a restart-stopped one.

`interrupted` is appended to `SessionStatus` after `reclaimed`, so the tags
of the existing variants on the SSZ wire do not change. A reader that
predates it does not tolerate it: `SessionStatus` has no catch-all variant
(its serde has no `#[serde(other)]`), so such a reader fails to decode a
JSON `"interrupted"`, and its SSZ decoding fails on the unknown tag. The
hub (and any other reader of uploaded or forwarded events) is therefore
upgraded before the recorders and launches that send `interrupted`; an
older reader fails on the event that carries it rather than misreading
it. No fallback variant is added: a status a reader cannot name is not
one it may silently map to another. Both statuses stay in `SessionStatus::is_terminal`'s set: a
monitor or waiter leaves on them, because no event of that execution
follows, and a resume opens the session again, as it always did for
`stopped`. Every other reader that read `stopped` before this decision
reads `interrupted` the same way (task derivation, the notification
channel's lifecycle and outcome, the operations settlement, the TUI's
cards), except the session view and the inbox, which this section
changes; giving an interrupted session's parent task, notification and
operation outcome a meaning of their own is not part of this decision.
One reader differs by a later operator decision (2026-11-13): a scheduled
task's run fails when a session of its task ends `interrupted`, so
`notify_on_failure` still alerts for a crash, while a `stopped` session
ends the run `Cancelled` and silent
([Scheduled-Tasks.md § Run history](Scheduled-Tasks.md#run-history)).

**Neither ends a wait.** In every channel (the session list and detail,
`ah session list` / `show`, a hub's projection of an uploaded recording,
and the inbox), a session whose wait for the operator is open when it
becomes `stopped` or `interrupted` keeps that wait, whichever kind it is:

- a turn end (b) stays `waiting_on_operator` and an inbox item, and is
  resumable from there: answering it resumes the session;
- an open question (a) stays one too, as
  [§ A question outlives its agent](#a-question-outlives-its-agent) already
  required.

A wait ends only as § A question outlives its agent says: answered (a resume,
a published state other than `waiting_on_operator` and `ended`, and for a
recorder that publishes no state, user input or a tool call) or by a final
status that ends the session's work. For a turn end that is every final
status but `stopped` and `interrupted`; for an open question, only
`cancelled` and `reclaimed`. The inbox and the session view read this one
rule from the one fold (`WaitFold`), so they agree on both statuses.

**Shown as such.** Without an open wait, the session view's `state` is
`stopped` for a `stopped` session and `interrupted` for an `interrupted`
one (`state_source: session-status`), never `ended`. With an open wait it
is `waiting_on_operator`, and the session's `status` beside it says that
the execution is stopped or interrupted, so a surface can say "stopped,
waiting for you" or "host lost, waiting for you". Its `state_source`,
`state_since` and `state_counts` are the wait's own, from the last state
the same execution published before its `ended`, never from the `ended`
publication and never from an earlier execution's (a `SessionResumed`
starts a new execution). When that execution published nothing before its
`ended`, the park holding the wait came from the agent's turn-end hook:
`state_source` is `turn-end-hook`, `state_since` the park's time, and no
`state_counts` are given. `legacy-park` stays the source of a recorder
that publishes no state at all.

### Abandoning a session is deleting it

> **Operator decision, 2026-11-10 (NI-OD6).** The inbox has no dismiss
> action and no age limit. A user who wants to abandon a session deletes
> the whole session; that is the only way. A sub-session within a task is
> deleted with a reason, and the reason is delivered to the agent that
> launched it.

- **The only release without an answer.** No inbox action, timer or
  configuration ends a wait. A wait (a question or a turn end) ends when
  it is answered, when the session's work ends with a final status that
  ends that kind of wait (§ A question outlives its agent, § A stop or a
  lost execution does not end a session), or when the session is deleted.
- **Deletion.** `DELETE /api/v1/sessions/{id}`, which `ah session cancel`
  and the WebUI's cancel action send, cancels the session (its agent is
  stopped and its workspace released) and removes it. It takes an optional
  `reason` (`{ "reason": "..." }`; `ah session cancel --reason <TEXT>`).
  Once it answers, the session is in no channel: not in the session list
  or detail, not in `ah session list` / `show`, not an inbox item, not a
  session-search hit and not a chat-history transcript, whatever its status
  was before (a session `stopped`, `interrupted` or exited on a question
  included, which the cancellation's own `cancelled` status does not reach
  because the session was already in a final status). A session the server
  holds only as a recording (a recorded or uploaded direct session with no
  store row) is deleted the same way, and the recording it leaves on disk
  does not bring it back to any channel, also after the server restarts:
  the deletion leaves a marker (`deleted.json`, with the time and the
  reason) in the session's recording directory, a recording that carries
  one is not a session, and the session index's catch-up, which indexes
  recordings without a store row, does not index it again. The deletion
  also removes the session's session-index entry. A body that is neither
  empty nor `{ "reason": ... }` (not JSON, another field, a reason that is
  not a string) is refused with `400` before anything is deleted; no body,
  an empty body, `{}`, `{ "reason": null }` and a blank reason are a
  deletion without a reason.
- **A deleted session is not created again.** No writer creates a store
  row under a deleted session's id. The one route that inserts a row under
  an id its caller chose, a direct session's registration
  (`PUT /api/v1/sessions/{id}/direct`), answers a marked id `410 Gone` with
  the code `session_deleted` and creates nothing, and so do that session's
  recording append and finalize; every other route that creates a session
  mints a fresh id, which no deleted session has. So the marker is consulted
  only where a session is found without a row, and there is no route that
  brings a deleted session back. An origin daemon that reads the `410` to
  a registration, an append or a finalize stops replicating that session to
  that server for good: it settles the session's upload to that server as
  given up and never registers it there again, across reconnections and
  daemon restarts. It also deletes its own copy of the session, so the
  deletion on a server deletes it on the machine that ran it too
  ([§ How an execution ends](#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 6, which on 2026-11-12 replaced the earlier rule that the daemon
  keeps its copy).
- **A sub-session's reason reaches its parent.** When the deleted session
  is a sub-session (its row records a parent in `parent_session_ids`), the
  server publishes the sub-session's `session.finished` to the parent
  session (the first of `parent_session_ids`, the session a blocker
  message names; [Sub-Session-Reporting.md](Sub-Session-Reporting.md#what-the-parent-is-told)).
  A session created with both `parentSessionIds` and `parentSessionId` keeps
  the order of `parentSessionIds` and has `parentSessionId` added last when
  it is not among them, so its first parent is the first of
  `parentSessionIds`.
  - _Outcome._ The sub-session's own final outcome when it had reached one
    (`completed` → succeeded, `failed` → failed), else `cancelled`: the
    deletion ended it (it was running, or `stopped`, `interrupted` or in
    another status that is not an outcome). The duration runs to the
    session's end when it had ended, else to the deletion.
  - _Reason._ The summary says the session was "deleted" and quotes the
    reason, labelled "reason given with the deletion (unverified)" and
    bounded like a failure cause (one line of at most 300 characters,
    control characters removed). The server does not check who sent the
    deletion (any caller that may delete the session may give a reason, an
    agent through `ah session cancel` or an SDK token included), so the
    reason is attributed to nobody: neither to the operator nor to Agent
    Harbor.
  - _No follow-up._ The event carries no follow-up command: a deleted
    session has no report to read (`ah session report` answers `404`).
  - _Reaching the parent._ Its `correlation_id` is the sub-session's. When
    the parent was already told a `session.finished` for it (a stopped or interrupted sub-session's
    `stopped` or `interrupted`, decision 3), the deletion **replaces** that entry: it is
    appended at a new id carrying `supersedes`, so it reaches a parent whose
    cursor is already past the earlier entry, and a parent that had not read
    that entry reads only this one. The deletion notice is final: a later
    `session.finished` for the same sub-session from another source (its own
    launch settling after the deletion cancelled it) leaves it as it is.
  - _Scope._ The parent is told only when the deleting caller can see it by
    the session list's scope rules (the caller's organization and active
    team); a parent the caller cannot see is told nothing.
  - _Delivery._ A deletion with no reason still tells the parent, without
    one. The parent agent receives it as every `session.finished`, through
    the notification channel
    ([Agent-Notification-Channel.md](Agent-Notification-Channel.md)): the
    server publishes it into the parent's queue in its notification store
    (the queue the parent's `ah agent notifications` reads) with source
    `agent_harbor:session_deletion`, under an allowlist that arms
    `session.finished` alone, and mirrors it into the parent's workspace
    feed. It is published once the session is deleted, and a failure to
    publish is logged rather than undoing the deletion; a server with no
    notification store tells no parent.

### How an execution ends (operator decisions, 2026-11-12)

> **Operator decisions, 2026-11-12.** They answer the six questions the
> NI-M3 hand-off of 2026-11-11 left open
> (`milestones/2026-11-05-Needs-Input-Classifier.milestones.org`, NI-M3 §
> Hand-off (2026-11-11)). Each one changed a rule of NI-OD5 or NI-OD6 that
> read the end of an execution as more final than it was.

1. **A `SIGTERM` at reboot or logout is `interrupted`, not `stopped`.**
   Nobody chose to stop the session, and it can be resumed. A recorder or a
   launch cannot tell a reboot's or a logout's `SIGTERM` from any other
   `SIGTERM` sent to its process, so every `SIGTERM` it receives is read as
   a lost execution. A deliberate stop is still `stopped`, because it never
   depends on that signal alone:
   - `ah session stop` and `POST /api/v1/sessions/{id}/stop`, a cancel and
     a rate-limit park (RAR5) reach a recorder as a stop over its
     task-manager connection (`TaskManagerMessage::Signal`), sent before the
     daemon retires or signals the session's process, which the recorder
     reads as a stop request, whatever the signal number. A recorder whose
     connection is not attached when the stop is made (it is still
     connecting, or reconnecting) is sent the stop when it attaches within
     a minute of the stop, while the row still holds the stop (`stopping`,
     `stopped` or `cancelled`) and no resume has recorded its start in the
     session's log since the stop (a `resuming` status, a `session_resumed`
     event or a local fork's attempt-started marker, the starts every
     resume path records before the session runs again,
     [§ A stop or a lost execution does not end a session](#a-stop-or-a-lost-execution-does-not-end-a-session));
     a session a resume has moved on since is not stopped again, even when
     the resumed execution's recorder attaches before the resume writes the
     row (amended 2026-11-15 when building it:
     a recorder that starts the daemon itself connects with backoff, and its
     agent can already run; amended 2026-11-24: the row alone let a kept
     stop reach a resume whose recorder attached first, and the stop cannot
     name its recorder, which mints its own identity when it attaches);
   - every other stop the daemon makes (a stop or cancel of a session whose
     launch it signals, `DetachedOwnerStop`) writes `stopping` to the
     session row before it signals anything. A row that reads `stopping` (or
     `stopped` or `cancelled`) keeps the operator's stop: a recorder's or
     launch's `interrupted` that reaches such a row, in the daemon's
     application of a status event or in a launch's settlement, is written
     `stopped` (or left `cancelled`), never `interrupted`.

   `SIGINT` (a person's Ctrl-C, or a headless recorder's interrupt) and the
   sandbox's `SIGQUIT` stay `stopped`. `SIGHUP` stays `interrupted`.

   _Why:_ `stopped` and `interrupted` lead to different handling. A stopped
   session waits for the operator to resume it. An interrupted one is what
   the supervisor's recovery rules restore and resume. A reboot read as
   `stopped` would leave every session the reboot ended dormant until someone
   noticed, and would tell the operator that someone chose to stop it. The
   signal alone cannot tell a reboot from a `kill`. Every deliberate stop in
   Agent Harbor is already recorded before or without that signal, so reading
   the signal as a lost execution loses no deliberate stop.

2. **A crash that exits with a code and no signal is `interrupted`**, as
   § States already defined it ("its agent process crashed"). An agent that
   exits with a non-zero code, was not killed by a signal and was not
   stopped (decision 1) ends its execution `interrupted`, not `failed`, in
   the recorder (both backends), in a launch that runs its agent without a
   recorder, and for a remote agent (decision 4). An exit with code `0` stays
   `completed`, except for a supervised session, whose exit 0 without a
   completion proof is a wait for the manager published `interrupted`
   ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) SS-15,
   operator decision 2026-11-23). An exit whose code the recorder never saw (its terminal
   closed first: `agent ended without reporting an exit status`) has no
   code to read, and stays `failed`. Because `interrupted` is dormant, an open question and a
   turn end both stay waits and inbox items, as for any lost execution. The
   exit is not lost: an `interrupted` session carries a `failure_reason`
   as a `failed` one does
   ([REST-Service/API.md](REST-Service/API.md), the session's
   `failure_reason`). Where the recorder reports the agent's exit status (the
   native PTY recorder), it reads `agent exited with status N` and
   `[exit] status=N` is logged as before. The passthrough recorder reports no
   exit status, so its session records no such error: on a single-user
   server the session detail reads the reason from the launch's stored
   report (`ah session report`) instead, and only when that report was
   finished by the current execution, after its latest start (a resume does
   not rewrite the report, so an older one is an earlier execution's).
   Decision 2 changes only how a bare exit code is read: a `failed` that a
   launch or recorder emits from a failure it observed itself (a task
   refused before it started, an agent whose command could not be executed,
   an ACP agent's model error) stays `failed`, and a recorder's
   `interrupted` that reads the non-zero exit such a failure produced does
   not replace it:
   - a launch's settlement keeps a row this execution already settled
     `failed` over its recorder's `interrupted`, and writes its own outcome
     instead of the recorder's `interrupted` when the launch observer
     annotated the stored report `agent-not-started` (the command supervisor
     could not execute the agent and exited `126` or `127`, or the launch
     returned before it handed the agent over). That override applies only
     to an `interrupted` the recorder read from a bare non-zero exit code: an
     `interrupted` from a `SIGTERM` or `SIGHUP` the recorder received, or
     from a signal death, is a lost execution (decision 1) even when it
     landed before the agent started, and is kept. A row that reads
     `stopping` still ends `stopped` (decision 1), whichever of these the
     recorder said. The settlement reads the row once, and the
     `session.finished` it publishes and the report it stores say what the
     row is left saying: `failed` with its cause for a kept or written
     failure, `cancelled` for a stop or a dormant end (decision 3 replaces
     that word);
   - the session view keeps a row's `failed` over a later recorded
     `interrupted`, as it keeps an operator's stop (§ A later settlement
     keeps a dormant status), and a recording's `failed` is not replaced by
     an `interrupted` that follows it in the same execution. An execution
     starts, for this rule and for everything the session view reads of
     "the latest execution" (its `failure_reason`, its agent's recorded
     exit, the stored report it finished), at a `queued`, `provisioning`,
     `resuming`, `running` or `paused` status, a `session_resumed` event, or
     a local resume attempt's marker; `stopping` and `pausing` belong to the
     execution they end.
     _Why:_ `failed` is an outcome. It ends a turn end's wait, so the
     operator's inbox item for a session that crashed mid-conversation would
     vanish, and recovery would not resume it. A crash is not the agent ending
     its work. Telling a crash from a deliberate error exit by the code alone is
     not possible, so the code is read as the crash § States names, and a
     failure that was actually observed keeps its own status. The observed
     failure usually ends the launch with a non-zero exit, and the recorder
     that wraps the launch sees only that exit, so without the two rules above
     the recorder's reading would relabel the failure as a crash. The reason a
     passthrough crash shows comes from the stored report because that is the
     only record of the exit such a session has (amended 2026-11-12 with the
     NI-M7 (2) review: the decision first said the reason always reads
     `agent exited with status N`, which only a recorder that reports the
     exit status records). The override of a crash for an agent that never
     started is limited to the crash because the annotation is also left by a
     launch that returns early on a `SIGTERM` (a reboot during startup), and
     that is a lost execution, not a failure; and one definition of an
     execution's start replaced four slightly different ones (a `failed`, a
     reason or an exit of an execution before a resume showed through when
     the resume recorded no `running`) (both amended 2026-11-13 with the
     second NI-M7 (2) review).

3. **A parent's `session.finished` carries the sub-session's real status and
   whether it can be resumed**, instead of `cancelled` for a stopped or
   interrupted sub-session. The outcome word in the summary is `stopped` or
   `interrupted` for those two statuses (`succeeded`, `failed` and
   `cancelled` keep their meaning), and the summary says the session can be
   resumed and with which command (`ah session resume <id>`). The event also
   carries two optional fields, `status` (the sub-session's `SessionStatus`
   word) and `resumable` (`true` exactly for `stopped` and `interrupted`),
   present only on `session.finished`
   ([Agent-Notification-Channel.md § Event shape](Agent-Notification-Channel.md#event-shape)).
   An `interrupted` sub-session's event is a `warning` (its execution was
   lost); a `stopped` one's stays `info`, like a cancellation. A fan-out
   folds a worker's `stopped` or `interrupted` into the run's outcome as it
   folded `cancelled`. A deletion's notice keeps its outcome rule
   (§ Abandoning a session is deleting it) and is never resumable.
   _Why:_ `cancelled` told the parent the work was called off for good. A
   manager agent reading it would relaunch the work or report it failed,
   when one `ah session resume` continues it with its context. With the
   status and the flag, the parent can choose without asking anyone. The
   fields are optional, and the summary repeats them, so readers and hooks
   that predate them keep working.

4. **`PtyExit` gets an optional signal, versioned so that old peers ignore
   it.** A recorder that reads its agent from a remote PTY source (the
   remote-session daemon's command-exec channel,
   [SSH-Remote-Sessions.md](SSH-Remote-Sessions.md) §4.5) then reads a
   remote signal death as a local one. The signal travels in a new frame,
   `PtyExitSignal`, appended to the task-manager union (so every existing
   selector keeps its tag). It carries a version byte (`1`), whether the
   child died by a signal, and the signal number (`0` when the platform
   does not say which: the remote daemon's PTY backend reports only that
   it was a signal). The daemon sends it on every exit, immediately
   **after** `PtyExit` on the same connection, and then closes the
   connection. A recorder that predates the frame stops reading at
   `PtyExit`, as it always did, so it never sees the frame and reads the
   exit exactly as before. A recorder that knows the frame reads one more
   frame after `PtyExit`, for at most a second: the signal frame gives it
   the signal, and the connection closing or anything else means no signal
   is known (a daemon that predates the frame), so it reads the exit as
   before. A sender never omits `PtyExit`. A reader ignores a signal frame
   whose version it does not know, as if none had come.

   What it changes: since decision 2 a remote agent's bare non-zero exit is
   `interrupted` already, and so is a remote signal death, whose exit code
   the PTY backend reports as `1`. The signal decides what kind of
   `interrupted` it is. Without it a remote signal death counts as a crash
   (`RecorderTerminalStatus::is_crash`): a launch that observed its agent
   never start settles it `failed`, and a parent's `session.finished`
   quotes the exit as the cause. With it, a remote signal death is a lost
   execution, as a local one is: it stays `interrupted` and quotes no
   cause.

   _Why:_ a remote session read a signal death differently from a local
   session reading the same event, so the same end showed differently
   depending on where the agent ran. Changing `PtyExit`'s own payload would
   make every older peer fail to decode the exit itself, and a follower
   that cannot decode the exit waits for the socket to close. The frame
   comes after `PtyExit`, not before it, because the recorder's remote
   reader ends at the first frame it cannot decode: a frame before
   `PtyExit` would cost a recorder one version older the exit itself,
   while one after it is never read by that recorder (amended 2026-11-13
   when building it: the decision first placed the frame before
   `PtyExit`, and said the change turns a remote signal death from
   `failed` into `interrupted`, which decision 2 had already done).

5. **The IDE plugins show `Stopped` and `Interrupted` as their own states,
   each marked resumable where that applies**, not as a failure. In VS Code's
   chat sessions, whose `ChatSessionStatus` has no such value, a stopped or
   interrupted session shows the label in its description and tooltip with
   no `Failed` status; Emacs and Neovim show the word with their own face or
   highlight, not the failure one. A `stopped` or `interrupted` session is
   marked resumable; a `failed`, `cancelled` or `completed` one is not.
   Agent Harbor has no JetBrains plugin today; when one is built it follows
   the same rule ([Editor-Support.md](Editor-Support/Editor-Support.md)).
   _Why:_ a stopped or lost session painted as `Failed` told the user that
   something broke, and hid that it can be continued. The editors should say
   what the session view and inbox say.

   Amended 2026-11-14 when building it: "marked resumable" is also an
   action. Each plugin offers a resume action for a resumable session, which
   sends `POST /api/v1/sessions/{id}/resume`
   ([REST-Service/API.md § Pause / Resume](REST-Service/API.md#pause--resume))
   through the plugin's own REST client, and refuses a session that is not
   resumable with a message and no request. A session record that carries an
   explicit `resumable` boolean, as `session.finished` does
   ([Agent-Notification-Channel.md § Event shape](Agent-Notification-Channel.md#event-shape)), is
   resumable exactly when that field says so; without one the status decides.
   A task row stands for several sessions, so a task is resumable when one
   of its sessions is and none of them is still live, and the action resumes
   the newest resumable one, newest by start time and not by the order the
   server lists the sessions in. Such a task shows that session's status, so
   `resumable` never stands beside a failure: a task holding a failed and a
   stopped session shows `Stopped`. The resume request does not block the
   editor, and a client that stops waiting for it (after 90 s) says the
   server may not have finished it rather than that it will happen: the
   daemon runs the resume inside the request, so a closed connection can
   stop it partway. Emacs and Neovim write the status word as they
   write every other status, in lower case (`stopped`, `interrupted`), in its
   own face or highlight, followed by `(resumable)` when the action applies;
   `cancelled` keeps VS Code's `Failed` status, since the decision names only
   the two dormant statuses. The per-editor gestures are in
   [Editor-Support.md](Editor-Support/Editor-Support.md).

6. **A hub delete also deletes the origin daemon's local copy.** The daemon
   removes its copy once the hub has recorded the deletion, by the same
   deletion a local `DELETE /api/v1/sessions/{id}` makes (the row, the
   session-index entry and a `deleted.json` marker in the recording
   directory), without publishing a second `session.finished` to a parent.
   It learns of the deletion in two ways:
   - while it still uploads the session, from the hub's `410
session_deleted` to a registration, an append or a finalize;
   - after the upload is done, from the hub over the daemon's reverse
     stream: the hub sends a session-deleted request for each deleted
     session of that origin, when the deletion happens if the origin's
     stream is connected, and on every new stream of that origin for every
     deletion the origin has not acknowledged yet. The daemon acknowledges a
     request once its copy is deleted (or it holds none), and the hub then
     forgets it. A daemon that predates the request answers it as an unknown
     request, which is not an acknowledgement, so the hub keeps it for a
     later daemon; a hub that predates it sends none, and that daemon keeps
     its copy of a session it has finished uploading.

   _Amended 2026-11-14 when building it:_ a server can delete only what it
   was given. The daemon deletes its copy only for a session it uploads to
   the server asking (under any catalog entry of the same address), and
   acknowledges a request naming any other session with nothing deleted;
   otherwise any server in a machine's catalog could delete that machine's
   sessions, including ones uploaded only elsewhere. Likewise only the hub's
   own `410` with the code `session_deleted` deletes the copy: a bare `410`
   (a proxy's, say) ends the upload as a refusal and deletes nothing. The
   hub records a deletion for the origin before the session's row goes, and
   forgets it if the row is not deleted after all, so an origin is never
   told of a session the hub still holds.

   This replaces the earlier rule, under which the daemon kept its copy and
   only stopped uploading. The origin does not forward the deletion to the
   other servers it uploads the session to: it stops uploading a session it
   no longer holds, and each of those servers keeps its copy until it is
   deleted there.

   _Why:_ deletion is the only way to abandon a session (NI-OD6). A copy the
   origin kept would still show in that machine's session list, inbox and
   search, so the user would have to delete the session twice and could not
   tell which deletion counted. The `410` reaches only a daemon that is still
   uploading. A session that ended before it was deleted never sees one,
   which is why the hub also sends the request over the reverse stream and
   repeats it until the daemon acknowledges it.

**Compatibility.** Pin 21 ships the hub that knows `interrupted` before any
recorder or launch sends it (§ A stop or a lost execution does not end a
session). Decisions 1 and 2 only make more executions end `interrupted`, so
they need that hub and nothing newer. Decisions 3 to 6 add optional fields,
an appended frame and a new reverse-stream request, each of which a peer one
pin older ignores or answers as unknown without changing what it does today.
A local daemon one pin older than the recorders and launches it serves (one
that kept running across an upgrade) does not send the task-manager stop
before it signals, and its session view lets the recorder's later
`interrupted` decide over its `stopped` row: until that daemon restarts, a
stop it makes can read `interrupted`. That reading is resumable, and a
`stopped` session is resumable as well, so nothing is lost by it.
A hub one pin older than the recorders it serves clears `failure_reason`
for every status but `failed`, so it shows no reason for a session a crash
left `interrupted` (decision 2): the status and the wait are right there,
and only the explanation is missing. That is a display gap only: the field
is optional, and decoding the session is unaffected. The same older hub
also lacks the observed-failure rules of decision 2: it lets a recorder's
later `interrupted` decide over a `failed` row and over a `failed` the
recording holds, so a failure that was observed, such as an ACP agent's
model error or a launch refused before its agent started, shows
`interrupted` there until the hub is upgraded. That too is display only:
the origin daemon's own view keeps `failed`, and an upgraded hub applies
the same rules to what it already holds. The older hub also reads a session whose
recorder is still tearing down after a crash as `running` until that
recorder exits (§ A later settlement keeps a dormant status), and takes a
tool's stderr for a session's `failure_reason`; each settles once the hub
is upgraded or the recorder is gone.

### Why "idle" is separate

A session that has never had a turn (launched with no prompt, or resumed
and not yet prompted) asks nothing of the operator. It is `idle`, not
`waiting_on_operator`, so it does not become an inbox item by being opened.
A session resumed after a restart keeps the state it had before the restart:
the restart capture (LU-AREQ9) carries it.

## Signals

Each state change is driven by a signal the runner (the session's recorder)
already receives or can read. The generic ones are those of
[Live-Upgrades.md § Generic signals](Live-Upgrades.md#generic-signals); this
section adds what each agent reports about sub-agents and background work.

### Claude Code

Measured on Claude Code 2.1.312, the version this fleet runs, from the
transcripts of 214 sessions on one host (§ Evidence).

| Signal                                                                                                          | Feeds                                                                       |
| --------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| `UserPromptSubmit` hook                                                                                         | `turn = running`                                                            |
| `Stop` hook                                                                                                     | `turn = ended`                                                              |
| the AskUserQuestion / permission screen (native question pipe)                                                  | `ui = question` (`waiting_on_operator`)                                     |
| the main transcript `<native id>.jsonl` and every sub-agent transcript `<native id>/subagents/agent-<id>.jsonl` | `sub_agents`, `background`, `watchers`, `schedules` (the task ledger below) |
| a user entry's `origin.kind` (`human`, `task-notification`, `peer`, `coordinator`, `auto-continuation`)         | that a turn started, and who started it (§ Turn starts)                     |
| the agent process exiting                                                                                       | every task of that process ends (rule T6)                                   |
| a `<synthetic>` API-error line with `error: "authentication_failed"`, or a proxy-passed `401` in the turn       | `waiting_on_operator`, reason `login_expired` (§ An expired login)          |

`SubagentStop` fires when a sub-agent finishes, but no hook announces that
a background task or Monitor started or ended, and none carries the task's
id, so the hooks alone cannot keep the ledger. The transcript can.

#### The task ledger (rules)

The runner follows the session's transcript files (the native session-file
watcher of [Unified-Capture-Path.md](Unified-Capture-Path.md) already tails
the main one) and keeps one ledger of tasks, keyed by task id:

- **T0. The ledger knows only a transcript the watcher follows.** The
  classes the ledger observes are known once the session watcher follows
  the agent's current main transcript: it has taken the transcript the
  agent writes now (a new one it found, or the resumed one handed over by
  the launch) and read it to its end. They are then counted from what the
  ledger reads, and an idle resumed agent that writes nothing is known with
  zero work, which is true: the earlier process's background tasks died
  with it. While the watcher follows no transcript (none taken yet, the
  resumed one left in the pre-spawn baseline, the recorder's "records as
  before" fallback) they are unobservable, never read as empty because the
  ledger runs (OD-19 (c)). A sub-agent's transcript does not stand for the
  main one; work the ledger reads before the watcher follows makes known
  only its own class. A fresh launch that has not yet written its
  transcript (Claude Code writes it with the first prompt) is therefore
  unobservable until then; it reaches no checkpoint either way, since no
  hook has yet made its turn observable. A runner that continues a
  recording also needs the ledger rebuilt from it (T10) before its classes
  are known.

  They stay known only while the watcher keeps following. A watcher that
  fails closed after following the main transcript (a second launch-valid
  session it cannot attribute, a source whose ownership changed, a lost
  lease or root, a resumed transcript rewritten under it) stops reading it,
  so the ledger's last counts would go stale: the classes return to
  unobservable from then on, and are never reported at those counts. They
  do not become known again while the agent runs: the lines the watcher no
  longer reads could open or end any task. Once the agent has exited they
  are known and empty, as T6 says, whichever came first.

  _Approved 2026-12-05 by ZK (T0: counts unobservable after the watcher fails closed)._

  > **Manager decision, 2026-11-12 (gates pin 21).** NI-M6's BEFORE sample
  > found every ledger-sourced session waiting on the operator with all
  > counts zero and nothing unobservable, while their screens showed
  > Monitors, shells, sub-agents and a pending wakeup. They were resumed
  > launches (`ah claude -- --resume <id>`) on builds that left the resumed
  > transcript in the watcher's baseline, so no line reached the ledger
  > (issue 2026-11-11, ledger-sourced sessions report no background work
  > their screens show; closed by 45ac9ee5b9).
  > c628f94e5b6 hands the resumed transcript to the watcher; this rule
  > closes the fail-open state wherever the watcher still follows none.
  > A live upgrade's resume is confirmed on this record unchanged
  > (Live-Upgrades.md § Stop and resume): a resumed agent whose transcript
  > the watcher follows reads zero work at its idle prompt, and one whose
  > transcript it does not take is not confirmed.

- **T1. Sub-agent start.** A `tool_result` whose `toolUseResult` has
  `status: "async_launched"` starts sub-agent `agentId`. A `SendMessage`
  result with `resumedAgentId` or `revivedAgentId` starts that sub-agent
  again: a finished sub-agent that is messaged runs again and notifies
  again (39% of the corpus's async sub-agents notified `completed` two to
  seven times). A foreground sub-agent (no `async_launched`) is a tool
  execution of the parent until its `tool_result`. Every main-transcript
  `tool_use` is a tool execution until its `tool_result`.
- **T2. Background command and watcher start.** A `toolUseResult` with
  `backgroundTaskId` starts a background command; the result of a `Monitor`
  tool call (`taskId`, `timeoutMs`, `persistent`) starts a watcher. An
  auto-backgrounded command (the 2-minute limit) has the same shape. The one
  exception is the notifications Monitor the LLM proxy synthesised in its
  first-response bootstrap: the proxy records that tool call's id
  ([Agent-Notification-Channel.md § Proxy first-response monitor bootstrap](Agent-Notification-Channel.md#proxy-first-response-monitor-bootstrap)),
  and the ledger leaves exactly the task that call started out of
  `watchers` ([NI-OD1](#ni-od1-monitors)). A Monitor the agent armed itself
  is a watcher, even one that runs `ah agent notifications`.
- **T3. Schedule.** The result of `ScheduleWakeup` (`scheduledFor`, epoch
  ms) is pending until it fires (a `system` line of subtype
  `scheduled_task_fire`, which takes the oldest pending wakeup) or until
  that time. A `ScheduleWakeup` result with `stopped: true` (and
  `cancelledWakeups`) ends the wakeup loop and cancels every pending
  wakeup. Crons are not tracked: no `CronCreate` result has been measured,
  so a session's crons read as none, which errs toward showing it.
- **T4. Ends.** A `<task-notification>` with `<task-id>` and a `<status>`
  (`completed`, `failed`, `killed`, `stopped`) ends that task. It appears as
  a `queue-operation` `enqueue` in the main transcript, and as an
  `attachment` of type `queued_command` in the transcript of the sub-agent
  that started the task. A notification without `<status>` (a Monitor
  event) ends nothing. A `TaskStop` / `KillShell` call ends its task.
- **T5. Nesting.** Sub-agent transcripts are read like the main one, so
  tasks a sub-agent starts, including its own sub-agents, enter the same
  ledger. They do **not** end with the sub-agent that started them: on this
  corpus such tasks notify the main agent after their parent finished, and
  ending them with it lowered precision (§ Evidence, rule R3 rejected).
- **T6. Process end.** Claude Code's background tasks and Monitors do not
  survive its process (verified in Live-Upgrades.md § Per-agent
  declarations), so when the agent process exits every task in the ledger
  ends.
- **T7. Deadlines.** A non-persistent Monitor ends at its start plus
  `timeoutMs` at the latest; it then sends a single notice and stops.
- **T8. Unobservable ends.** A background command whose end no rule above
  observes can stay in the ledger after it has ended (on this corpus,
  mostly commands started by sub-agents that never sent a notification).
  The ledger keeps it as running, with no presumed end
  ([NI-OD3](#ni-od3-a-bound-on-unobservable-background-work)): the session
  stays `waiting_on_background` until the command is seen to end or the
  agent process exits (T6). The relay keepers (Live-Upgrades.md
  § Generic signals) see the same commands under a process id, not the
  task id, so a keeper's exit cannot end a task until NI-M3 links the two
  (by the command line and its output file); until then the recorder
  counts a Claude Code command once, from the ledger, and does not add the
  keeper's copy.
- **T9. The queue.** Claude Code records its input queue in the main
  transcript: an `enqueue` (a task notification, a Monitor event, a prompt
  typed while the agent works) is queued input, which starts a turn by
  itself, so a session whose last task has notified is still
  `waiting_on_background` until the agent takes the notification. A
  `remove` (`delivered_to_agent`, `absorbed_mid_turn`) takes the item whose
  `content` it carries (more than half of the corpus's removes were not
  of the oldest item); a `dequeue` carries no content and directly follows
  the `enqueue` it takes (97% of the corpus's dequeues), so it takes the
  newest. Either one starts the turn, if one is not running. An agent that
  ends a turn with input queued starts the next turn at once, so an item
  still queued 60 s after a `Stop` was taken without a record naming it, and
  counts as taken: a lost record cannot hide a session.
- **T10. A runner that continues a recording rebuilds the ledger from it**
  (operator decision, 2026-11-13). The recorder records in the session's
  AHR the **ledger projection** of every transcript line it applies to the
  ledger (§ The ledger projection): what the ledger reads from the line,
  not the line itself. A runner that continues a recording (the new runner
  of a live upgrade, a rollback's runner; Live-Upgrades.md § Stop and
  resume, step 5) reads the projections its predecessors recorded and
  replays them, in recorded order, through its ledger before the ledger
  takes a line from its own watcher. Each projection is replayed at its
  line's own time, or at the time the predecessor applied it for a line
  without one. It then records `session.activity.ledger-rebuilt` with the number of
  projections replayed. The ledger's classes stay unobservable until the
  rebuild is complete, and once it is, they are known when T0 holds. A
  recording made before this rule holds no projections, and it rebuilds an
  empty ledger.

  A recording whose projections cannot all be read (a projection whose
  payload does not decode, a read error, a tail cut inside a block) leaves
  the rebuild incomplete, as does a session with no recording. The runner
  logs why, records no `ledger-rebuilt`, and never reads the classes as
  empty. They stay unobservable only until the transcript the watcher
  follows reaches a quiescent point (manager's answer, 2026-11-14), never
  for the session's whole life: the first moment, once T0 holds, at which
  the session's turn has ended and the ledger, fed only this runner's own
  lines and the turn's boundaries, reports every class empty (no tool call,
  sub-agent, background command, Monitor or wakeup open, and nothing
  queued) makes them known, from then on. A turn end with any of them still
  open leaves them unobservable until it ends or expires (T3, T7, T9) while
  the turn stays ended, or until a later turn end. What
  the unread projections held cannot change a count from there: the tasks
  they described were the earlier agent's, which T6 ended, and the
  runner's own agent starts none that the ledger does not read.

  What the rebuild restores is the ledger's own memory, not tasks: the tool
  calls by id, so a result read after the restart is read as its call's.
  The tasks of the agent those lines describe are not restored into the
  record. In a live upgrade that agent has exited before the new runner
  starts its own (§ Stop and resume, step 3), so T6 has ended them all:
  none of Claude Code's tasks survives its process. For the same reason the
  rebuilt ledger forgets the calls that agent was still waiting on and the
  wakeups it had scheduled, so the next process's wakeup is the one its
  fire takes. The counts after a live upgrade are therefore zero, and they
  are known at
  once because the new runner's watcher follows the resumed transcript from
  its launch (the adopted runner names the session it resumes,
  AHR-Event-Fusion.md § Native Session Ownership Invariant, rule 4), so T0
  holds as soon as the rebuild is complete.

#### The ledger projection

The projection of a transcript line keeps what the ledger reads from it
and drops the rest. A projected line gives the ledger the same signals as
the line it was made from, whatever the ledger's state, with two
differences that change no count: a queued item's text is its reduction
(below), the same in the `enqueue` and in the `remove` that names it, and
a background command or a Monitor is described by its tool's name rather
than its command. That is the rule the projection is tested
against (`crates/ah-agent-activity/tests/ledger_projection.rs`, and every
session-state scenario). It is a JSON object
with the line's `type`, `timestamp` and `isSidechain`, and:

| Line                                              | Kept                                                                                                                                                                                                                                                                                                            |
| ------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `assistant`                                       | `isApiErrorMessage`; `message.model` only when it is `<synthetic>`; each `tool_use` block's `id` and `name`, and of its `input` only `task_id` and `shell_id` (a command is not kept: a heredoc can hold a file or a secret)                                                                                    |
| `user` with tool results                          | each `tool_result` block's `tool_use_id`, and its content only when it records an interrupt (reduced to `[Request interrupted by user`); of `toolUseResult` only `status`, `agentId`, `backgroundTaskId`, `resumedAgentId`, `revivedAgentId`, `taskId`, `timeoutMs`, `persistent`, `scheduledFor` and `stopped` |
| `user` prompt                                     | `origin.kind`, `isMeta`, `isCompactSummary`, `isVisibleInTranscriptOnly`, and the text reduced to the prefix the ledger tells it by (a local command's record, an interrupt, a `Stop` hook's feedback), or to nothing                                                                                           |
| `queue-operation`                                 | `operation`, and the `content` reduced to its notifications                                                                                                                                                                                                                                                     |
| `system` (`scheduled_task_fire`, `turn_duration`) | `subtype`                                                                                                                                                                                                                                                                                                       |
| `attachment` of type `queued_command`             | its `prompt`, reduced as a queue `content` is                                                                                                                                                                                                                                                                   |

A queue `content` or a queued command's `prompt` is reduced to one
`<task-notification>` block per block that names a task, with only its
`<task-id>` and `<status>`, and nothing of the rest: a prompt typed while
the agent works reduces to nothing. Two queued items whose reductions are
equal are one to a `remove` that names either, which takes the first: the
count is the same (T9). A line that gives the ledger nothing
in any state is not recorded: one of another type, a `system` line of
another subtype, an attachment other than a queued command.

The projection holds no prompt text, tool output, command or file content, so the
recording keeps no second copy of what the session's other events already
carry. The AHR records it as a `SessionActivityObservation` named
`session.activity.ledger-line`, whose payload is the projected line. It is
written to the AHR only: it is neither sent to the daemon nor relayed to
viewers, and a reader that does not know the name skips it.

#### Turn starts

Besides the `UserPromptSubmit` hook, the transcript shows a turn starting
or continuing; this matters because `UserPromptSubmit` does not fire for
every turn, and a `Stop` hook's feedback continues a turn after its `Stop`:

- a main-transcript `user` line with an `origin` (`human`,
  `task-notification`, and the meta lines of `peer`, `coordinator` and
  `auto-continuation`), a plain prompt that is not meta, and the meta line
  `Stop hook feedback: …`;
- a `dequeue` or `remove` of the queue (T9), and a `scheduled_task_fire`;
- the agent's own output (any main-transcript `assistant` line).

Not turn starts: Claude Code's records of local commands (`<command-name>`,
`<local-command-stdout>`, `<local-command-caveat>` and their kin, written
for `/exit`, `/model`, `/rate-limit-options`), a compaction's summary
(`isCompactSummary`, `isVisibleInTranscriptOnly`), and other meta lines.

Turn ends without a `Stop`: an interrupt (`[Request interrupted by user`,
as a prompt or inside a pending tool call's result) ends the turn and its
pending tool executions, and a `<synthetic>` assistant message (an API
error such as a rate limit, `isApiErrorMessage`) ends the turn.

A main-transcript `system` line with subtype `turn_duration` ends the
turn: Claude Code writes it once a turn is over and its `Stop` hooks have
run. After an ordinary `Stop` it ends the turn again at its own, later
time, and later evidence starts the next turn as usual. It is the only end of a
turn whose `Stop` hook blocked it until Claude Code's block cap overrode
the hook (the `/goal` feature's "Goal paused"): each block's `Stop hook
feedback` line is written after the `Stop` hook reached the runner and
continues the turn, and no `Stop` follows the last one. Without this
rule the session stays `working` until the operator writes again.

Every time is the line's own `timestamp`, never the time the runner read
it, so a transcript read again after a restart gives the same deadlines.
Evidence starts a turn only when it is newer than the last turn end, and
every turn end carries its own time (`ParkedAt`): the `Stop` hook's
arrival, or the time of the line that ended the turn. The runner reads the
transcripts after the hook, and the turn's own last lines, written before
the `Stop`, must not undo it.

### Other agents

| Agent       | Turn end                                                | Sub-agents and background work                                                 | Classes observed |
| ----------- | ------------------------------------------------------- | ------------------------------------------------------------------------------ | ---------------- |
| Codex       | `notify` `agent-turn-complete`, rollout `task_complete` | none reported; background terminals live in the app-server daemon (assumption) | tool executions  |
| Grok        | `Stop` / `StopFailure` / `StopCancelled` hooks          | none                                                                           | tool executions  |
| OpenCode    | root `session.status` idle (AH plugin)                  | child sessions in the plugin's events (assumption, unmeasured)                 | tool executions  |
| AntiGravity | `Stop` hook                                             | none                                                                           | none             |
| Amp         | none                                                    | none                                                                           | none             |

For these agents `needs_input` keeps today's meaning (the turn-end signal),
because every self-resuming class is unobservable and reads as empty. Each
agent's `## Live-upgrade declaration` names the signals; a declaration that
gains a sub-agent report moves that agent onto the full rule.

## Where the state is computed and how it travels

**Serves:** NI-AREQ1, LU-AREQ8.

- **The runner decides.** The recorder that owns the agent's PTY holds the
  session's `ActivityTracker` (`crates/ah-agent-activity`), feeds it the hook
  events, the task ledger and the screen, and derives the state with one
  function, `session_state(tracker)`, over the tracker's record and the two
  facts it keeps beside it (whether a turn has run, whether the agent
  exited). Nothing downstream re-derives
  it from raw events.
- **The park is emitted only for `waiting_on_operator`.** On a `Stop` with
  self-resuming work, the recorder does **not** emit `SessionAwaitingInput`.
  It emits it once the state has been `waiting_on_operator` for the quiet
  period of 5 s (the one OD-19 (a) sets for the checkpoint), however it got
  there: a `Stop` with nothing running, or the last task ending while the
  turn is ended. A turn that continues within the quiet period (a `Stop`
  hook's feedback, a queued notification taken at once) is therefore never
  a wait. A question opens the wait at once: it cannot resolve by itself.
  Every consumer of the
  park (the inbox, `ah session list`, the notification channel, analytics,
  the Manager) is right without a change, including a REST server older
  than this change.
- **Every state change is published.** The recorder emits
  `SessionActivityObservation { name: "session.activity.state", payload }`,
  an existing union variant (no wire change), with the JSON payload:

  ```json
  {
    "state": "waiting_on_background",
    "source": "claude-task-ledger",
    "since": 1793570580000,
    "counts": {
      "sub_agents": 2,
      "tool_executions": 0,
      "background": 1,
      "watchers": 1,
      "schedules": 0,
      "queued_input": 0
    },
    "unobservable": [],
    "next_deadline": 1793572380000
  }
  ```

  `next_deadline` is the earliest T3 or T7 deadline, so a reader can
  say when the state can next change by itself. `source` is
  `native-question` while an open question decides the state, and the
  feed's own source otherwise. A class the agent cannot observe is absent
  from `counts` and named in `unobservable`. When a parked session leaves
  `waiting_on_operator` without a hook (a peer message, a notification
  taken), the recorder also emits `SessionResumed`, so a consumer that
  reads only the park is released too.

  The recorder runs this feed for Claude Code with its session-file
  watcher, both in the passthrough recorder and in the native (TUI)
  recorder. It feeds the ledger every line the watcher reads, from the main
  and the sub-agent transcripts (a sub-agent's lines carry
  `isSidechain: true`), and the clock once a second. It records each line's
  ledger projection in the AHR, and a runner that continues the recording
  rebuilds its ledger from those projections (T10). While it runs, the
  ledger alone keeps `sub_agents`, by agent id (T1): the `PreToolUse` /
  `SubagentStop` hooks of Live-Upgrades.md report the same sub-agents by
  call id and are not applied, or each sub-agent would count twice. Every
  other launch parks on its turn-end hook at once, as before this change,
  and publishes no state.

- **The REST server keeps it, and tools read it.** The session list and
  detail responses of the REST server and of the hub, and `ah session list
--json` / `ah session show --json`, carry these optional fields beside
  `awaiting_input`, at the top level of the session object, where the
  session's `activity` record is flattened (a client that predates them
  ignores them), so fleet managers and other tools read the state instead
  of scraping panes:

  | Field                | Value                                                                                                                                                                                                                                                                                                                            |
  | -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | `state`              | `idle`, `working`, `waiting_on_background`, `waiting_on_operator`, `stopped`, `interrupted` or `ended` (§ States)                                                                                                                                                                                                                |
  | `state_source`       | what decided it: `claude-task-ledger` (hooks and the transcript ledger), `turn-end-hook` (an agent with no sub-agent report), `native-question`, `session-status` (the session's status: `stopped`, `interrupted` or `ended`), `legacy-park` (no state published: `waiting_on_operator` from a park, `working` from its release) |
  | `state_reason`       | ☐ for `waiting_on_operator`, the wait's reason, named as the inbox item's `kind` (`blocked_question`, `permission_gate`, `login_request`, `login_expired`, `ended_turn`, …; [§ An expired login](#an-expired-login))                                                                                                             |
  | `state_since`        | when the session entered the state (epoch ms)                                                                                                                                                                                                                                                                                    |
  | `state_counts`       | `{ sub_agents, tool_executions, background, watchers, schedules, queued_input }`                                                                                                                                                                                                                                                 |
  | `state_unobservable` | the classes this agent's signals cannot observe                                                                                                                                                                                                                                                                                  |

  `awaiting_input` remains the `needs_input` predicate (`state =
waiting_on_operator`); a consumer keys on `state` and falls back to
  `awaiting_input` where it is absent.

  On a single-user server, the inbox and the session view's
  `awaiting_input` and `state` read one fold (`crates/ah-rest-server/src/inbox.rs`,
  `WaitFold`). Once a session has published a `session.activity.state`, its
  park is released only by `SessionResumed`, a published state other than
  `waiting_on_operator` and `ended`, or a final status that ends it; a
  `tool_use` or `user_input` event releases nothing. A published `ended`
  (the agent's exit) releases no park: the final status that follows it
  does, and `stopped` and `interrupted` release none
  ([§ A stop or a lost execution does not end a session](#a-stop-or-a-lost-execution-does-not-end-a-session),
  operator decision NI-OD5, 2026-11-10). An open question's park is also
  kept through `completed`, `failed` and `finished`, and only `cancelled`
  and `reclaimed` of the final statuses release it
  ([§ A question outlives its agent](#a-question-outlives-its-agent),
  operator decision, 2026-11-10). The
  session watcher forwards the sub-agents' transcripts as well as the main
  one, so a running sub-agent's tool calls arrive as `tool_use` while the
  main agent's question is open, and a question needs input whatever else
  runs (NI-AREQ1). The recorder's own state already tells the operator's
  answer from that work: it publishes `working` when the question closes.
  A session whose recorder publishes no state (a recorder that predates
  this change, or an agent without the feed) keeps the earlier rule: any
  tool call or user input after the park releases it.

  A hub's session list and detail project these fields from the recording
  each direct session's origin uploads, through the same fold. The list
  reads them from the summary the server keeps as the recording is written
  ([§ Recording summaries are kept as recordings are written](#recording-summaries-are-kept-as-recordings-are-written));
  the detail copies the session's wait-state row
  ([§ The wait state is kept per session](#the-wait-state-is-kept-per-session)).
  (The session list of a multi-tenant server replays no recordings and
  carries none of them.)

- **Hub registration.** A session registered with the hub carries its last
  `state` (coordinated with the hub-session-identity work), so a
  hub that has not replayed the session's events still classifies it.
- **Live Upgrades.** The checkpoint reads the same tracker. The Claude Code
  declaration's `sub_agent_report` is the task ledger (transcript): NI-M5
  measured it against real Claude Code 2.1.312 on 2026-11-13 (the lab
  `ni_m5_real_claude_lab`: a background sub-agent, a background command and
  a Monitor, whose transcript lines have the shapes the scenarios' stand-in
  writes and replay through the ledger to one task of each class while they
  run and none once they have notified), and the version probe exercises it
  with a sub-agent check of its own (Live-Upgrades.md § Versions no
  declaration covers). Its `sub_agents` class is observable through the
  ledger once the watcher follows the main transcript (T0).
- **Every recording runs its own ledger, on its own transcript** (operator
  decision, 2026-11-12; the mechanism confirmed by the operator on
  2026-11-13, AHR-Event-Fusion.md rule 3). Concurrent recordings of one agent home and
  workspace (two host-home launches, the concurrent reviewers of
  `ah implement --loop rigid`) each follow the transcripts that the agent's
  session map names for their own agent process, and no other
  ([AHR-Event-Fusion.md § Native Session Ownership Invariant](AHR-Event-Fusion.md#native-session-ownership-invariant),
  rule 3), so none is left without a ledger because another one recorded
  first, and no transcript reaches two ledgers. Which agents that covers:
  - **Claude Code**, whose live-session registry names each session's
    process: every recording runs its ledger;
  - **Codex** on Linux, whose process holds its rollout open: every
    recording follows its own rollout (Codex has no ledger, and observes tool
    executions only; § Other agents);
  - **every other agent**, and Codex elsewhere: no session map. A second
    concurrent recording of one home and workspace runs without native
    ingestion, as before, and the classes its transcript would report are
    unobservable.

  Where the ledger follows no transcript of the recording's own agent (no
  session watcher; or a transcript it cannot attribute to its agent, such as
  an agent in a PID namespace this host cannot check while another recording
  shares its home and workspace), `sub_agents` and every class only the
  ledger reports are unobservable (T0) and block the checkpoint, as OD-19 (c)
  requires, and are never read as empty. Claude Code's `SubagentStart` /
  `SubagentStop` hooks do not stand in for the ledger: the amendment that
  counted sub-agents through them where the ledger does not run was rejected
  (operator decision, 2026-11-12), since it worked for one agent only and
  left the recording that lost the lease without its ledger.

### The wait state is kept per session

**Serves:** NI-AREQ1. Operator decision NI-OD8 (2026-11-17), milestone M16
(`milestones/2026-10-14-Inbox-Prioritization.milestones.org`). Amended
2026-11-18 by the M16 implementation, as listed at the end of this section.

A single-user server keeps one `session_wait_state` row per session: the
fold over the session's events (`WaitFold`), its projection (`state`,
`state_source`, `state_since`, `needs_input`, and for a wait its `kind`,
`entered_at`, `question`, `request_id`, `wait_source` and budget pause), and
the session status it was projected with. `wait_source` is the request of
the latest park of the wait that names one (a stop hook's, a question's, a
login's or an approval's), shown as `awaiting_input_source`, as the session
detail showed it before the rows; `request_id` is the request an
answer to the inbox item resolves, which a login or an approval does not
name. A multi-tenant server keeps no rows yet: its
request and delivery logins hold no authority on the table until its hosted
grants are designed, and its reads stay as they were.

- **One ordered stream per server.** Each row is advanced from one ordered
  stream of the session's events, so no event is applied twice and none out
  of order:
  - on a server that keeps recordings (it has a recordings directory), the
    stream is the session's `events.ahr`. The server mirrors the events its
    store appends into that file, which also holds what only the recording
    has (the daemon's local recorder, uploaded frames). Where the file
    cannot be trusted for a session, the row is marked `partial` and the
    backfill rebuilds it from the session's merged history (its
    `session_events` and its recording, sorted by time, as every reader of
    a history merges them):
    - a delivery: the journal commits it in SQL first and projects it into
      the file afterwards, possibly much later (a recovery after a
      restart), so its place in the file is not its place in the session's
      order. The row is marked in the transaction that commits the delivery,
      and again when the maintainer meets the projected record, whose event
      it does not apply. Once that fold is written the maintainer rebuilds
      the row from the merged history itself, as one backfill step, so a
      delivered answer leaves the inbox when its record is folded; a rebuild
      that fails or is overtaken leaves the row to the backfill. A record is
      a delivery's when the journal's two reserved fields are top-level keys
      of its payload, not when its text names them;
    - a store event whose mirror into the file fails (its lock, its writer
      or its flush): the row is marked right after. A crash between the SQL
      commit and the mirror leaves the event in SQL only, unmarked, until
      the session's row is rebuilt for another reason (a known gap,
      2026-11-18);
    - a fold whose row write fails: the summary is written, and the row
      marked, so the list does not wait on the row.

    The recording-summary maintainer
    ([§ Recording summaries are kept as recordings are written](#recording-summaries-are-kept-as-recordings-are-written))
    advances the row as it folds the file, in the transaction that writes
    the recording's summary, so the row trails the file by one fold, as
    the summary does;

  - on a server without recordings, the stream is `session_events`, and
    the row is advanced in the transaction of each append.

- **Positions and marks.** The row keeps a high-water mark per stream:
  `store_seq` (`session_events.seq`) and `recording_seq` (the record's
  ordinal among the file's agent events, from 1, not its `event_idx`, which
  each writer chooses and which can repeat). An event at or below its
  stream's mark is not applied again.
- **What touches the row.** The events the fold reads: parks, questions,
  logins, approvals, budget trips and approvals, resumes, published
  `session.activity.state`, terminal statuses, and the `tool_use` and
  `user_input` events that release a wait whose recorder publishes no state.
  Once a session has published a state, its `tool_use` and `user_input`
  events never change the fold and are not written.
- **`origin`.** `live`: created with its session, before its first event,
  so every event was applied. `backfill`: built from the whole history (a
  replay, or a fold of the whole recording of a session with no
  `session_events`). `partial`: started by an event of a session that had
  no row, so earlier events are missing; or marked because its stream could
  not be trusted (above); or folded from a recording while the session also
  has `session_events`. The backfill rebuilds it, and it counts as
  `unknown`. A recording that disappears takes the row with its summary: a
  new file for the session is numbered from its start again.
- **`fold_version`.** The version of the fold's rules that built the fold.
  An event applied to an older fold keeps its version, so the backfill still
  refolds it.
- **`version`.** Raised by every write of the row, and higher after a
  delete and re-create than before it. A writer that read the row, worked
  from it and writes back (the backfill after its replay, the maintainer
  after its fold) writes only if the version is still the one it read, and
  only for a session that still exists; otherwise it tries again later. A
  re-import forgets the row in its own transaction, so a fold of the old
  recording cannot write it back.
- **Status.** A status written by this server's store re-projects the row
  as it is written. Other writers of `sessions.status` (the daemon's
  recorder, its start-up interruption of the sessions it no longer runs,
  the rate-limit wake, the delivery journal's resumes) do not; a reader
  that finds a row's status different from the session's re-projects the
  row through the same write first, with the status the `sessions` table
  holds when the row is written (read in the writing transaction). So a
  row is not read with a status the session had changed before the read
  began; only the server's readers do this, and only where rows are kept.
  The drifted rows are re-projected 256 to a transaction, so a restart that
  interrupted thousands of sessions costs a few commits, not one each. The
  inbox does not wait for those writes: it reads each drifted row as its
  catch-up will write it (the same projection, with the status the
  `sessions` table holds when the read begins) and starts the writes in the
  background once it has answered, so they do not compete with the read.
- **Reads.** The inbox, the session list and the session detail copy the
  row's columns and never fold or re-apply a status, so they agree by
  construction. The list and the detail copy `awaiting_input`,
  `awaiting_input_source` (the row's `wait_source`, or its `request_id` for
  a row written before that column), `state`, `state_source`, `state_since`
  and the counts; the session's own status
  is still reconciled with its recording as before, but the wait is the
  row's, projected with the `sessions` status. A server whose session store
  keeps no rows (a multi-tenant one, or one over the in-memory test store)
  reads each session's wait as before the rows existed, from its history
  (decision 2026-11-18). A connected server's session in a daemon's merged
  list shows that server's own wait. A session without a row shows `state = "unknown"` and is no
  inbox item; `GET /api/v1/inbox` says how many sessions are unknown
  ([REST-Service/API.md § Inbox](REST-Service/API.md#inbox)). The inbox
  reads no history: an item whose session's cache-warmth estimate has not
  been hydrated is answered without one, and the hydration is queued in the
  background.
- **Backfill.** A background task builds the rows of sessions with no row,
  a `partial` row or an older `fold_version`, newest first, eight at a
  time, from the session's history (on a server with recordings, its
  recording in file order), with the compare-and-set above.
  `GET /api/v1/inbox`'s `backfill {done, total}` and `ah health` show its
  progress. It runs at start-up, pass after pass until a pass finds nothing
  to do, then looks again every 10 seconds (rows a live event started,
  rows an upgrade left at an older fold version); a session whose history
  cannot be read is passed over until then. `ah health` shows it as the
  `info` finding `inbox.backfill-in-progress` of its `inbox` check
  ("inbox backfill: 4380/4612 sessions indexed, 232 not yet indexed"),
  and the WebUI's inbox line as "232 sessions not yet indexed
  (4380/4612)"; while the line shows, the bell's empty list does not say
  "Nothing waits for you". A read-only server (one built without the
  task executor, to replay or inspect a database) runs no backfill: it
  starts no background task, and a session without a row shows
  `unknown` there.

Amendments made by the M16 implementation (2026-11-18), against the design
note and plan this section was written from:

1. One mark per stream (`store_seq`, `recording_seq`) instead of one `seq`.
2. `origin` (`live`, `backfill`, `partial`) instead of `source = backfill`.
3. One ordered stream per server, instead of "in the event's transaction"
   on every path: on a server with recordings the row is written in the
   recording summary's transaction, a fold after the event (review finding
   H1: two streams applied independently re-opened released waits).
4. The recording position is the record's ordinal in the file, not
   `event_idx` (review finding H2).
5. `version` and the compare-and-set on it (review findings M6, M8).
6. Status writes outside the server are caught up by the reader through
   the write path, instead of each writer updating the row in its own
   transaction (review finding H3).
7. The inbox does not wait for a cache-warmth hydration.
8. Readers copy the row and never re-apply a status: the row holds the
   status it was projected with.
9. The recording summary keeps no wait (fold version 3), and the
   maintainer wakes the inbox's readers (the cache-expiry notifier, the
   evaluation scheduler) when a fold changes what a session waits on.
10. A server whose store keeps no rows reads as before (above), so the
    inbox tracker keeps its per-session folds only there; on a single-user
    server it keeps only its settings, its change signal and the budget
    trips.
11. The file is not the one stream for deliveries and failed mirrors: the
    row is marked `partial` and rebuilt from the merged history (review of
    commit `a57b201648`, findings 1, 2, 4, 5, 6).
12. The row keeps the wait's source (`wait_source`, fold version 2); a
    delivery is recognised by its payload's keys; the maintainer rebuilds a
    delivered session's row at once; drifted statuses are caught up in
    batches, and the inbox reads drifted rows re-projected in memory while
    they are written in the background (third review of M16, 2026-11-24).

### Recording summaries are kept as recordings are written

**Serves:** NI-AREQ1. Operator decision, 2026-11-11 (agent-harbor#673).

The session list and the inbox read what a session's recording says
(its status, its activity and wait state, its agent and model) from a
summary the server keeps as the recording is written. They do not read
the recording. Before this change, every `GET /api/v1/sessions` decoded the whole
`events.ahr` of every session it listed, up to a thousand per call, and a
fleet hub's four async workers spent their time on that alone.

- **One row per recording.** `recording_summaries` (both database
  backends) holds, per session that has an `events.ahr`:
  - the fold over its events, the one "The REST server keeps it" (above)
    describes and the list projects: its status and when it was set,
    the times of its first and latest event, its agent and model, its
    workspace, its failure reason, its activity, and the count of its
    agent events. Since fold version 3 (milestone M16) it keeps no wait:
    a session's wait is its row of
    [§ The wait state is kept per session](#the-wait-state-is-kept-per-session),
    which the maintainer advances from the same blocks in the same
    transaction;
  - where the fold stopped: the recording's file identity, the offset
    just past the last complete block folded, the recording's first 256
    bytes and the 256 bytes before that offset, and the recording's
    length and modification time at that point;
  - `latest_record_at`: when the recording last grew, the time in the
    header of the newest block the fold has read (RFC 3339). The fold
    takes it from the block headers it reads anyway and decodes no payload
    for it, so it is not part of the fold's rules and has no fold version
    of its own. A row written before this column has none until the
    backfill gives it one (below);
  - `fold_version`, the version of the fold's rules that wrote it.
- **Kept as the recording is written.** Every writer of an `events.ahr`
  writes through `AhrEventWriterRegistry`: the recording upload
  (`recording/append`), QUIC recording ingest, an import, the session
  store's own sessions, and direct sessions. After each write, flush,
  truncation or finalize, the registry tells the summary maintainer which
  session changed. The maintainer is a background task:
  - It reads the recording from the row's offset, decodes only the blocks
    appended since, folds them into the stored fold and writes the row
    in one statement.
  - It runs at most one fold per session at a time; a change that
    arrives during a fold causes one more fold after it.
  - Folds run on the blocking pool, a bounded number at once.
  - A fold task that ends without finishing (its runtime shut down, or it
    was aborted) leaves its session free to be folded by the next change.
  - No request waits for a fold. A row trails its recording by the time
    of one fold, normally well under a second.
  - A process that writes recordings beside the server's registry (the
    daemon's recorder) is given the same maintainer for its own registry,
    so that its sessions are not left to the backfill below.
- **The recording stays the source of truth.** A fold starts again from
  the recording's beginning when the recording is another file than the
  one the row followed, is shorter than the row's offset, or no longer
  has the row's first bytes or the row's bytes just before its offset (a
  re-import, or a recorder that created the file again). A truncation for a re-import deletes the row
  while it holds the session's events lock, and a fold of that session
  that began reading the recording before the truncation, in the process
  that made it, keeps no row and is made again from the file as it is
  then, whether the truncation came before its row was written or while
  the write waited for the transaction. A truncation by another process
  sharing the recordings directory is noticed only by the comparison of the
  recording with the row's position. A recording whose next block
  cannot be decoded keeps a row that says so. Such a recording has no
  summary, as a recording that could not be read whole had none before
  this change, until it changes again.
- **Backfill and missed writes.** At start-up, and every 10 minutes after
  that, the maintainer compares every recording with its row and folds
  each one that differs: no row yet, another file identity, another length
  or modification time, or a `fold_version` older than the server's. This runs
  in the background, a bounded number of recordings at a time. It builds
  the rows of recordings written before this change, and of writes whose
  notification was lost to a crash or to a recording written outside the
  registry. On the first start after the upgrade it reads every
  recording once. The hub's 3,445 recordings take minutes, and requests
  are served throughout.
  A row of an older `fold_version` is listed as it is until its fold is
  redone.
  A row without `latest_record_at` (folded before the column existed) is
  given the recording's modification time that the row already keeps, when
  its file was last written. This is not a refold: no recording is read
  and no fold runs, it is one row update per recording, so the rule that
  ended and imported sessions refold lazily does not apply to it. The
  backfill fills such rows after its folds, newest recording first, one
  row at a time at its pace, at most 100,000 in a pass and the rest in the
  next pass, and tells the roster and the recent recordings, as a fold
  does, so the list shows the value at once. A later fold of that
  recording replaces the value with its newest block's header time. A
  session that only waits (on a question, say) appends nothing, so no fold
  would give it one.
  A backfill only deletes a row for a recording it finds missing:
  a recordings directory that cannot be listed ends the pass without
  changes, and a recording that cannot be `stat`ed for any reason but not
  existing keeps its row.
- **Readers read rows only.** These read only rows; none of them opens,
  stats or decodes an `events.ahr`:
  - the list's reconciliation of its store sessions with their
    recordings;
  - the sessions it lists from their recording alone, and their order,
    newest recording first by the row's modification time, as before;
  - its active-status scan window;
  - the inbox's candidates that have no store row (the inbox reads which
    sessions wait from their wait-state rows, and a recording-only
    session's other fields from its summary).

  A store session whose recording has no row yet is listed from its store
  row alone. A recording-only session without a row is not listed until
  its first fold. That is normally within a second of its first write,
  and after the upgrade, once the backfill reaches it. The session detail,
  the event streams and the chat history still read the recording itself,
  as before.

- **A session was updated when its recording last grew.** The list and
  the show report a session's `updatedAt` as the later of its latest
  event's time and its row's `latest_record_at`
  ([Session-Analytics.md](Session-Analytics.md): activity advances
  `updatedAt`). The list's fold reads only the session-info records, so
  without the column a session whose last records were tool calls, logs
  or usage would list the time of its last status. The show reads that
  one column of the row, on a server whose list reads the rows. A
  session's `endedAt` stays its events'.

- **Deletion.** Deleting a session ([§ Abandoning a session is deleting it](#abandoning-a-session-is-deleting-it))
  deletes its row. A recording carrying `deleted.json` gets no row, and
  the backfill skips it.
- **Prompt text.** A row keeps the session's task prompt and the title
  taken from its first prompt in plain columns, as `tasks.prompt` keeps a
  store session's prompt, so the list shows them for a recording-only
  session without opening its recording (operator decision, 2026-11-11).
  They are among the plaintext copies of
  [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md)
  item 5, which encrypting `daemon.sqlite` (SDS3) covers.
- **Multi-tenant servers** replay no recordings for their list (above) and
  keep no rows.

## Scenario Files

**Serves:** NI-AREQ2.

Session-state scenarios live in `tests/scenarios/session-state/` and are
specified in [Scenario-Format.md § Session-state scenarios](Scenario-Format.md#session-state-scenarios).
Each is a list of steps; a step is something the agent does (fire a hook,
append a transcript line to the main or a sub-agent transcript, show a
question, exit) or the clock advancing, and carries the state expected
after it:

```yaml
name: background_subagent_outlives_the_turn
agent: claude-code
steps:
  - hook: UserPromptSubmit
    expect: { state: working, needsInput: false }
  - transcript: { asyncAgentLaunched: { agentId: a1, description: 'Review' } }
    expect: { state: working, subAgents: 1 }
  - hook: Stop
    expect: { state: waiting_on_background, needsInput: false, checkpoint: false, subAgents: 1 }
  - transcript: { taskNotification: { taskId: a1, status: completed } }
    expect: { state: waiting_on_background, subAgents: 0 } # the notification resumes the agent
  - hook: UserPromptSubmit
    origin: task-notification
    expect: { state: working }
  - hook: Stop
    expect: { state: waiting_on_operator, needsInput: true, checkpoint: true }
```

The same files are played at two levels:

1. **The detector.** The steps are turned into tracker signals and every
   `expect` is checked against `session_state` and the checkpoint predicate
   (`crates/ah-agent-activity`, fast, no processes).
2. **End to end.** A stand-in `claude` executable plays the steps under the
   real recorder, daemon and REST server: it runs the hook commands the
   launcher installed, writes the transcript files where Claude Code writes
   them, and pauses after each step until the test has compared
   `ah session show --json`, the inbox (`GET /api/v1/inbox`) and the
   recorded `session.activity.state` with the step's `expect`.

The stand-in replaces Claude Code only: it emits the hook payloads and
transcript lines measured from Claude Code 2.1.312 (§ Signals), so the
recorder, the task ledger, the daemon and the REST server under test are
the shipped ones. A separate lab test (NI-M5) runs real Claude Code against
the scenario mock to confirm the shapes on each new Claude Code version.

The required scenarios:

| Scenario file                                  | What it proves                                                                                                                  |
| ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `background_subagent_outlives_the_turn.yaml`   | one background sub-agent outlives the main turn; then resumes it and the session needs input                                    |
| `two_background_subagents.yaml`                | two sub-agents; the session needs input only after the second ends and the agent stops                                          |
| `nested_subagents.yaml`                        | a sub-agent starts its own sub-agent and a background command; both stay in the ledger after their parent finishes (T5)         |
| `background_shell.yaml`                        | a background command (explicit and auto-backgrounded) keeps the session `waiting_on_background`                                 |
| `monitor.yaml`                                 | a Monitor keeps the session out of the inbox but is a safe checkpoint; it ends at its deadline (T7)                             |
| `subagent_finishes_and_resumes.yaml`           | a sub-agent's notification resumes the main agent with no operator input                                                        |
| `question_while_subagents_run.yaml`            | a question asked while sub-agents run needs input at once, and stops needing it when answered                                   |
| `subagent_tool_use_during_a_question.yaml`     | a running sub-agent's tool calls while a question is open do not answer it: the session needs input until the question closes   |
| `turn_end_with_nothing_running.yaml`           | a plain turn end needs input and is a checkpoint                                                                                |
| `scheduled_wakeup.yaml`                        | a pending wakeup keeps the session out of the inbox until it fires                                                              |
| `agent_exit_ends_its_tasks.yaml`               | the agent process exits with tasks in the ledger: they end and the session is `ended` (T6)                                      |
| `unobservable_background_end.yaml`             | a background command that never notifies keeps the session `waiting_on_background` however long it runs (T8, NI-OD3)            |
| `stop_hook_feedback_continues_the_turn.yaml`   | a `Stop` hook's feedback, and peer and auto-continuation messages, continue the turn: not a wait                                |
| `stop_hook_block_cap_ends_the_turn.yaml`       | a turn whose `Stop` hook blocked it until Claude Code's cap overrode the hook ("Goal paused") ends at `turn_duration`           |
| `late_transcript_line_after_stop.yaml`         | a line written before the `Stop` and read after it does not restart the turn                                                    |
| `local_command_and_interrupt.yaml`             | a local command is not a turn; an interrupt ends the turn and its pending tool calls                                            |
| `subagent_revived_by_send_message.yaml`        | a finished sub-agent messaged again runs again, and the session waits on it until it notifies again                             |
| `compaction_api_error_and_tool_interrupt.yaml` | a compaction is not a turn; an API error, and an interrupt inside a tool result, end the turn                                   |
| `queued_notifications.yaml`                    | a `dequeue` takes the newest item and a `remove` the one it names; an item no record takes stops blocking 60 s after the `Stop` |
| `fresh_session_is_idle.yaml`                   | a session with no turn yet is `idle`, not an inbox item                                                                         |

## Evidence

Measured on 2026-11-07 by replaying every Claude Code transcript on one
fleet host through the shipped detector (`ClaudeTaskLedger` and the
`ActivityTracker`, every rule of § Signals): 214 sessions and 4,366
main-agent `Stop`s (each `stop_hook_summary` line, where Claude Code records
that its `Stop` hooks ran), Claude Code 2.1.312, main and sub-agent
transcripts merged by timestamp. Each `Stop` is judged at the end of the
5 s quiet period, as the inbox sees it (§ Where the state is computed). The
**ground truth** of a `Stop` is what started the next main turn: an
operator prompt (`origin.kind: human`, or a plain prompt with no origin) or
the session's end means it waited on the operator (385 `Stop`s); anything
else (a task notification, a peer message, a further `Stop` with no prompt
between) means it resumed by itself. The host's sessions were live, so the
two runs below differ by one `Stop` of ground truth. The detector runs
without the bound (the operator's decision on
[NI-OD3](#ni-od3-a-bound-on-unobservable-background-work)); the breakdowns
after the table were measured with it.

| Classifier                                                 | Flagged | Precision | Recall |
| ---------------------------------------------------------- | ------: | --------: | -----: |
| Today: every `Stop` needs input                            |   4,366 |     0.088 |  1.000 |
| The quiet period alone, without the ledger                 |   4,293 |     0.090 |  1.000 |
| `waiting_on_operator`, with the 2 h bound NI-OD3 proposed  |     194 |     0.851 |  0.429 |
| `waiting_on_operator`, no bound (the detector)             |     140 |     0.886 |  0.321 |
| With the bound, Monitors not blocking (NI-OD1 alternative) |     724 |     0.278 |  0.522 |

Today about nine in ten turn ends put in front of the operator are
sessions that go on by themselves. The detector flags 96% fewer turn ends,
and a flagged one is a real wait more than eight times in ten.

Both figures of the detector are lower bounds of what an operator sees,
because the ground truth is coarse:

- **Recall.** Every operator prompt counts as a wait on the operator, also
  one typed while the agent still worked. Of the 147 operator-resumed
  `Stop`s the detector called `waiting_on_background`, 111 held an item
  that sent its status notification after the `Stop` (it was still
  running, so the operator typed into a working session), 2 held only
  queued input, and 34 held an item that never notified (T8's case, mostly
  commands started by sub-agents).
- **Precision.** Of the 29 `Stop`s the detector flagged that resumed by
  themselves, 15 were followed by a task notification the ledger did not
  attribute to a running task, 12 by a peer message, which no detector can
  predict, and 2 by another `Stop` (a scheduled wakeup firing). NI-M2's
  follow-up attributes the task notifications.

NI-M6 measures the same on the live hub, against the sessions' screens.
The replay is `cargo run -p ah-agent-activity --example replay_transcripts
-- [PROJECTS_DIR] [--bound]` (`--bound` measures the rejected 2 h bound); it prints counts only.

## Open decisions

These are proposals with the default this design uses until the operator
decides.

### NI-OD1: Monitors

_Approved 2026-12-18 by ZK (NI-OD1/OD2, edit drought, expectations; q-20261218T191348-453867)._ A running Monitor keeps a session out of
the inbox (`waiting_on_background`) but does not block a checkpoint
(LU-AREQ8 unchanged), except one Monitor: the notifications Monitor that
Agent Harbor's proxy synthesised in its first-response bootstrap. The proxy
records the id of that tool call, and the task ledger leaves exactly the
task it started out of `watchers` (T2). A Monitor the agent armed itself
still counts, even one that runs `ah agent notifications`.

On a fleet host's Claude Code sessions (2026-11-12 to 2026-12-11: 628
sessions, 22,233 turn ends with only Monitors running, the bootstrapped one
left out), the Monitor itself resumed 83% of such waits and the operator 7%;
of the waits not yet woken after 15 minutes, 94% and 5%. The alternative, a
session whose only running work is Monitors needs input, has precision 0.28
against the decision's 0.85 (§ Evidence).

### NI-OD2: Scheduled wakeups

_Approved 2026-12-18 by ZK (NI-OD1/OD2, edit drought, expectations; q-20261218T191348-453867)._ A pending `ScheduleWakeup` is work in flight
([NI-OD8](#ni-od8-what-is-inbox-worthy-and-where-the-state-is-kept)): it
keeps the session `waiting_on_background` until it fires (its delay is at
most an hour), and the card says when.

☐ **Wakeup turns that do not progress.** _Approved 2026-12-19 by ZK (NI-OD2 attention pre-filter, signals of a session without a Manager, 15-minute drought)._ On the corpus of NI-OD1, 31% of consecutive turns that a wakeup or
a loop re-injection started (2,914 of 9,468) end with a report that repeats
the previous one, and the operator answered 1% of them; 3,674 turn ends ask
the operator in prose with no interactive question, and the operator
answered 24%. Each such turn is an attention signal for the session's
Manager, which already looks into a stalled session: a stall or halt wakes
the session's Manager ([Manager-Agent.md § Triggers](Manager-Agent.md#triggers)),
and the event fork it wakes investigates
([FM-AREQ25](Manager-Agent.md#fm-areq25-events-are-processed-by-short-lived-event-forks-seeded-from-the-journal-how-long-a-fork-lives-is-a-knob---loop-smart)).
In front of that fork sits an optional, cheap pre-filter: a decision agent
(Claude Haiku 5.5, a fixed prompt, about $0.002 a check) reads the last
turns and answers `waiting_on_operator`, `stuck` or `working`. A `working`
signal is dropped; the others wake the fork, the pre-filter's answer
attached. The pre-filter decides only whether the fork is woken, never what
is done: raising the session to the inbox is the fork's decision. It is
turned on and off with `[manager.attention_pre_filter] enabled`, which is
`true` by default ("We can try this"; _Manager decision 2026-12-19, open to the operator's veto._); with it off,
every attention signal wakes the fork. The operator (2026-12-19): "We can
try this. Doesn't the spec already say that a manager fork would look into
such sessions? I guess this may be an optional cheap pre-filter".

☐ **A session without a Manager.** _Approved 2026-12-19 by ZK (NI-OD2 attention pre-filter, signals of a session without a Manager, 15-minute drought)._
A signal meant for a session's Manager goes to the operator's inbox, as an
item of the session, when the session has no Manager. A session has no
Manager when it carries no `manager` block (it consented to none, as the
operator's own interactive sessions do), or when its workspace has no running
Manager at that moment (_Manager decision 2026-12-19, open to the operator's veto_; [Manager-Agent.md § Triggers](Manager-Agent.md#triggers),
"The Manager a wake is for"). A passed `expect_input_by` of such a session raises an
item of its own kind, `input_overdue`, not a `stalled_session`: the operator
set the expectation, and sees that it passed
(_Manager decision 2026-12-20, open to the operator's veto_;
[Inbox-Prioritization.md → Inbox Items](Inbox-Prioritization.md#inbox-items)). That covers its edit
drought and its attention signals, a passed `expect_input_by` (_Manager
decision 2026-12-19, open to the operator's veto_; only the operator's
credentials set it on such a session,
[Manager-Agent.md § FM-AREQ56](Manager-Agent.md#fm-areq56-a-manager-sets-a-sessions-expectations-and-a-stalled-session-wakes-it)),
and every such signal added later (_Manager decision 2026-12-19, open to the operator's veto_). With the pre-filter on, a
`working` signal is dropped there too (_Manager decision 2026-12-19, open to the operator's veto_).

### NI-OD3: A bound on unobservable background work

**Decided by the operator, 2026-12-11 (relayed by fm-mgr):** no bound.
Background work whose end Agent Harbor cannot observe keeps its session
`waiting_on_background`; nothing presumes it ended (T8). On the corpus the
detector then flags 140 turn ends at precision 0.886 and recall 0.321
(§ Evidence).

A background command whose end Agent Harbor cannot observe would hide its
session forever. **Proposed before the decision:** the ledger presumes such a command ended 2 hours after it started
(`inbox.background-presumed-ended-after`, default `"2h"`), and the session's
card shows "background work presumed ended". Sub-agents are not bounded:
their end is always observed. On the corpus the bound raises recall from
0.321 to 0.429 at a small cost in precision (0.886 to 0.851), and it is what keeps a
session whose command never notifies from staying hidden.
Alternative: no bound, relying on T6 and the keeper link alone.

### NI-OD4: A question while sub-agents run

**Decided by the operator, 2026-12-11 (relayed by fm-mgr):** confirmed as
proposed. A question, permission or login prompt needs input at once, even
while sub-agents run, because nothing but the operator answers it
(NI-AREQ1's last clause).

### NI-OD5: A turn end whose session is `stopped`

**Decided by the operator, 2026-11-10:** `stopped` is not overloaded; a
deliberate stop is `stopped`, a lost host, recorder or crashed agent process
is `interrupted`, neither ends a session, and a turn end's wait survives
both in every channel, so the session view follows the inbox
([§ A stop or a lost execution does not end a session](#a-stop-or-a-lost-execution-does-not-end-a-session)).
Before it, the session view read a stopped turn end as `ended` while the
inbox kept the item.

### NI-OD6: Dismissing a question whose session will not be resumed

**Decided by the operator, 2026-11-10:** no dismiss action and no age
limit in the inbox. Abandoning a session is deleting it, and a deleted
sub-session's reason is delivered to the agent that launched it
([§ Abandoning a session is deleting it](#abandoning-a-session-is-deleting-it)).
Proposed before the decision: an explicit dismissal from the inbox, or a
bound on the age of such an item.

### NI-OD7: How an execution ends

**Decided by the operator, 2026-11-12:** a reboot or logout `SIGTERM` and a
crash's non-zero exit are `interrupted`; a parent's `session.finished` carries
the real status and a resumable flag; `PtyExit` gains a versioned signal; the
IDE plugins show `Stopped` and `Interrupted`; a hub delete deletes the origin
daemon's copy
([§ How an execution ends](#how-an-execution-ends-operator-decisions-2026-11-12)).

### NI-OD8: What is inbox-worthy, and where the state is kept

**Decided by the operator, 2026-11-17** (through the agent-upgrades
manager; design: `DESIGN-persisted-wait-state.md`, approved the same day, M1
☐ for pin 25).

- **Inbox-worthiness.** The operator: "a lot of the inbox items are not
  really inbox-worthy - a session that has paused waiting on a monitor with
  a goal active is not something that needs input."
  - A turn that ended while work is in flight is `waiting_on_background`,
    not an item. Work in flight means an armed Monitor or watch, background
    shells or tasks, background sub-agents, a scheduled wakeup or loop, or
    an active /goal.
  - Its turn end enters the inbox only when that work is done and nothing
    else is pending.
  - An explicit question (a question to the operator, a permission prompt,
    a menu) stays an item even then.
  - /goal is read from its banner on screen under per-version verdicts, with
    the transcript as cross-check. Until then it is unobservable.
- **Liveness never removes an item.** The operator: "A session that's on a
  turn end is not necessarily dead. It may well need input. If a manager
  agent is configured to the workspace, it's going to examine the session
  first and it may decide to steer it or ask a question for how to proceed."
  - NI-OD5 and [§ A question outlives its agent](#a-question-outlives-its-agent)
    stand.
  - A dead agent is a displayed attribute, not an exclusion.
  - The wait state says whether the item is **with the Manager** (claimed,
    or its evaluation still planned:
    [Manager-Agent.md § The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler))
    or **needs the operator**.
- **Unobservable background work** is shown, labelled "background work not
  observable", never hidden on a guess.
- **Sources.** Contract-grade sources decide whenever they are conclusive:
  the LLM proxy (in flight, stop_reason, question tool calls), the recorder
  (processes, liveness), AH's hooks and ACP. The TUI grid, the agents' state
  files and their transcripts only fill gaps, per agent version with a
  verdict, and never overrule a conclusive contract signal. An unrecognized
  screen is reported as unrecognized, never guessed; each one is recorded
  with a text-free fingerprint for the verdict process.
- **One persisted state** (☐ M1). The wait state is kept per session in the
  server's database and updated at ingest from one ordered stream of the
  session's events (amended 2026-11-18:
  [§ The wait state is kept per session](#the-wait-state-is-kept-per-session)).
  The session list, the session detail and the inbox read that one row.
  - History replay is only a background backfill, with progress.
  - Today three copies disagree: the list's recording summary, the
    detail's per-request replay, and the inbox's in-memory fold
    (`issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org`).
